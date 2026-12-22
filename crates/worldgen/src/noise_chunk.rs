//! `NoiseChunk` cell interpolation (`NoiseChunk`).

#[cfg(test)]
use rustc_hash::FxHashMap;

use mc_data::block::BlockState;

use crate::aquifer::{
    disabled_substance, Aquifer, AquiferNoise, AquiferSampler, FluidPicker, NoiseBasedAquifer,
    SampleVolume,
};
use crate::blender::{BlendOutput, Blender, CarvingFilter};
use crate::density::{
    Axis, BinaryKind, BlendSamples, DensityFunction, FunctionContext, Node, UnaryKind,
};

/// Direction of a node's value as the block Y coordinate varies at fixed
/// `(x, z)` (bulk column fills), classified structurally at wrap time.
/// `Any` means monotone with a direction fixed only by runtime signs of
/// Y-constant factors; endpoint ranges are valid for every non-`None` arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YDir {
    None,
    Inc,
    Dec,
    Const,
    Any,
}

fn ydir_flip(d: YDir) -> YDir {
    match d {
        YDir::Inc => YDir::Dec,
        YDir::Dec => YDir::Inc,
        other => other,
    }
}

/// Pointwise sum / min / max combination of two Y-monotone directions.
fn ydir_combine(a: YDir, b: YDir) -> YDir {
    match (a, b) {
        (YDir::Const, other) | (other, YDir::Const) => other,
        (YDir::Inc, YDir::Inc) => YDir::Inc,
        (YDir::Dec, YDir::Dec) => YDir::Dec,
        _ => YDir::None,
    }
}

/// Per-`DensityFunction` bulk-column plan, built once in [`wrap_df`] from the
/// compiler's `depends_on_axis` table plus the wrap assignment. Looked up by
/// `(df.min_v allocation, wraps allocation)` because fills receive only
/// `(&DensityFunction, &[WrapKind])`.
struct BulkPlan {
    /// A Y-independent subtree using only identity and UniformY wraps may be
    /// evaluated once per column and replicated over Y, bit-exact.
    const_y: Vec<bool>,
    /// Structural Y-monotonicity at fixed `(x, z)`; endpoint values bound the
    /// value over any Y interval when this is not `None`.
    y_mono: Vec<YDir>,
    /// Subtree may be point-evaluated (endpoint probes) during a slice fill:
    /// every wrap is `Identity`/`UniformY`/`CacheOnce` and no blend,
    /// beardifier or interpolated node occurs.
    point_safe: Vec<bool>,
}

type BulkPlanKey = (usize, usize);

fn bulk_plan_key(df: &DensityFunction, wraps: &[WrapKind]) -> BulkPlanKey {
    (
        df.min_v.as_ptr() as usize,
        wraps.as_ptr() as usize,
    )
}

/// Stable identity of a compiled graph for [`BulkPlanCache`]: the `min_v`
/// allocation address. A cache entry holds an `Arc` clone of just that
/// allocation, so it stays alive (and cannot be recycled by a different
/// graph) for exactly as long as the entry exists; dropping the entry drops
/// the clone. Retaining only the `min_v` Arc — not a whole
/// `DensityFunction` clone — keeps the pointer key sound without also
/// pinning the graph's beardifier and side tables in the cache.
fn bulk_graph_key(df: &DensityFunction) -> usize {
    df.min_v.as_ptr() as usize
}

/// Wrap-layout category of one node. [`build_bulk_plan`] depends only on
/// these categories, never on the per-chunk slot ids inside the variants,
/// so a plan built for one chunk's wraps is reusable by another chunk whose
/// wraps differ only in ids.
fn wrap_category(wrap: &WrapKind) -> u8 {
    match wrap {
        WrapKind::Identity => 0,
        WrapKind::Interpolator(_) => 1,
        WrapKind::CacheOnce(_) => 2,
        WrapKind::UniformY(_) => 3,
    }
}

fn bulk_signature_matches(signature: &[u8], wraps: &[WrapKind]) -> bool {
    signature.len() == wraps.len()
        && signature
            .iter()
            .zip(wraps)
            .all(|(&cat, wrap)| cat == wrap_category(wrap))
}

struct BulkPlanEntry {
    /// Held so the graph key (its `min_v` allocation) cannot be recycled
    /// while this entry is cached. Never read back — that is the point.
    #[allow(dead_code)]
    min_v: std::sync::Arc<[f32]>,
    signature: Vec<u8>,
    plan: std::sync::Arc<BulkPlan>,
}

#[derive(Default)]
struct BulkPlanCacheInner {
    by_graph: rustc_hash::FxHashMap<usize, Vec<BulkPlanEntry>>,
}

/// Cross-chunk bulk-plan reuse, owned by `RandomState` (one per world/seed):
/// the first `NoiseChunk` built against a graph pays the
/// [`build_bulk_plan`] allocation, later chunks clone the `Arc` instead of
/// rebuilding three per-node vectors per wrapped function.
pub(crate) struct BulkPlanCache {
    inner: std::sync::Mutex<BulkPlanCacheInner>,
}

impl BulkPlanCache {
    /// Cap on cached graphs; beyond it the cache is cleared wholesale
    /// (entries `Arc`s already handed to live chunks stay valid). Bounds the
    /// graph clones a long-lived `RandomState` accumulates over custom
    /// datapack compiles.
    const MAX_GRAPHS: usize = 256;

    pub(crate) fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(BulkPlanCacheInner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BulkPlanCacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get_or_build(
        &self,
        df: &DensityFunction,
        wraps: &[WrapKind],
    ) -> std::sync::Arc<BulkPlan> {
        let key = bulk_graph_key(df);
        {
            let inner = self.lock();
            if let Some(entries) = inner.by_graph.get(&key) {
                for entry in entries {
                    if bulk_signature_matches(&entry.signature, wraps) {
                        return entry.plan.clone();
                    }
                }
            }
        }
        // Build outside the lock; a racing thread may win the insert, in
        // which case its plan is returned and this build is dropped.
        let plan = std::sync::Arc::new(build_bulk_plan(df, wraps));
        let signature: Vec<u8> = wraps.iter().map(wrap_category).collect();
        let mut inner = self.lock();
        if let Some(entries) = inner.by_graph.get(&key) {
            for entry in entries {
                if bulk_signature_matches(&entry.signature, wraps) {
                    return entry.plan.clone();
                }
            }
        }
        if !inner.by_graph.contains_key(&key) && inner.by_graph.len() >= Self::MAX_GRAPHS {
            inner.by_graph.clear();
        }
        inner.by_graph.entry(key).or_default().push(BulkPlanEntry {
            min_v: df.min_v.clone(),
            signature,
            plan: plan.clone(),
        });
        plan
    }
}

impl Default for BulkPlanCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Children of `node` written into `out` (at most 4); `IntervalSelect`
/// functions and spline coordinates are handled by callers directly.
fn small_children(node: &Node, out: &mut [u32; 4]) -> usize {
    match node {
        Node::Unary(_, a)
        | Node::BinaryConst(_, a, _, _)
        | Node::Clamp { input: a, .. }
        | Node::Slice { input: a, .. }
        | Node::BlendDensity(a)
        | Node::Cache(a)
        | Node::Interpolated { input: a, .. } => {
            out[0] = *a;
            1
        }
        Node::Binary(_, a, b) | Node::Pow { base: a, exponent: b } => {
            out[0] = *a;
            out[1] = *b;
            2
        }
        Node::Round { input: a, multiple: b, .. } => {
            out[0] = *a;
            out[1] = *b;
            2
        }
        Node::Lerp { alpha, first, second } => {
            out[0] = *alpha;
            out[1] = *first;
            out[2] = *second;
            3
        }
        Node::RangeChoice {
            input,
            when_in_range,
            when_out_of_range,
            ..
        } => {
            out[0] = *input;
            out[1] = *when_in_range;
            out[2] = *when_out_of_range;
            3
        }
        Node::FindTopSurface {
            density, upper_bound, ..
        } => {
            out[0] = *density;
            out[1] = *upper_bound;
            2
        }
        Node::Noise { shift_x, shift_z, .. } => {
            let mut n = 0;
            if let Some(s) = shift_x {
                out[n] = *s;
                n += 1;
            }
            if let Some(s) = shift_z {
                out[n] = *s;
                n += 1;
            }
            n
        }
        Node::IntervalSelect { .. } | Node::Spline(_) => usize::MAX,
        Node::Constant(_)
        | Node::Gradient { .. }
        | Node::Shift { .. }
        | Node::BlendAlpha
        | Node::BlendOffset
        | Node::Beardifier
        | Node::OldBlendedNoise(_)
        | Node::EndIsland(_)
        | Node::DistanceToPoint { .. } => 0,
    }
}

fn build_bulk_plan(df: &DensityFunction, wraps: &[WrapKind]) -> BulkPlan {
    use crate::density::TilingMode;
    let n = df.node_count();
    let mut safe = vec![false; n];
    let mut point_safe = vec![false; n];
    let mut const_y = vec![false; n];
    let mut mono_finite = vec![false; n];
    let mut y_mono = vec![YDir::None; n];
    let mut kids = [0u32; 4];
    for i in 0..n {
        let idx = i as u32;
        let node = df.node(idx);
        // Categories whose point value can depend on chunk blend state or
        // position-scanning state beyond the node graph itself; excluded
        // from both safety classes regardless of `depends_on_axis`.
        let blendy = matches!(
            node,
            Node::BlendAlpha
                | Node::BlendOffset
                | Node::BlendDensity(_)
                | Node::Beardifier
                | Node::Interpolated { .. }
        );
        let mut child_ok = |flags: &[bool]| -> bool {
            match node {
                Node::IntervalSelect { input, functions, .. } => {
                    flags[*input as usize] && functions.iter().all(|&f| flags[f as usize])
                }
                Node::Spline(sp) => sp
                    .headers
                    .iter()
                    .all(|h| flags[h.coordinate as usize]),
                _ => {
                    let c = small_children(node, &mut kids);
                    kids[..c].iter().all(|&ch| flags[ch as usize])
                }
            }
        };
        // UniformY has a point value keyed by (x,z), so an invariant
        // parent can reuse it without disturbing a CacheOnce array.
        safe[i] = matches!(wraps[i], WrapKind::Identity | WrapKind::UniformY(_))
            && !blendy && child_ok(&safe);
        point_safe[i] = matches!(
            wraps[i],
            WrapKind::Identity | WrapKind::UniformY(_) | WrapKind::CacheOnce(_)
        ) && !blendy
            && child_ok(&point_safe);
        const_y[i] = safe[i] && !df.depends_on_axis(idx, Axis::Y);
        // Provably-finite guard for endpoint pruning, hereditary over every
        // child: the node's own compiler bounds must be finite and it must
        // never produce NaN, no descendant may break finiteness either, a
        // `BinaryConst` constant must be finite, and a `Lerp` alpha must be
        // bounded. Heredity matters through `Min`/`Max`, which mask a NaN
        // operand (`min(NaN, 10) == 10`): `min(0 * (100 * big_ramp), 10)` is
        // `10, 0, 10` over Y although both masked endpoints are finite, so
        // finite endpoints alone do not bound the interior. Finite subtrees
        // keep their direction claims below.
        let mut finite = df.min_value(idx).is_finite()
            && df.max_value(idx).is_finite()
            && !df.may_be_nan(idx);
        if let Node::BinaryConst(_, _, c, _) = node {
            if !c.is_finite() {
                finite = false;
            }
        }
        if let Node::Lerp { alpha, .. } = node {
            if !df.min_value(*alpha).is_finite() || !df.max_value(*alpha).is_finite() {
                finite = false;
            }
        }
        mono_finite[i] = finite && child_ok(&mono_finite);
        y_mono[i] = if const_y[i] {
            YDir::Const
        } else if matches!(wraps[i], WrapKind::UniformY(_))
            && point_safe[i] && !df.depends_on_axis(idx, Axis::Y)
        {
            // A CacheOnce descendant prevents bulk replication, but
            // UniformY's point value still has no Y dependency.
            YDir::Const
        } else {
            match node {
                Node::Constant(_) => YDir::Const,
                Node::Gradient {
                    axis,
                    tiling,
                    from_coordinate,
                    to_coordinate,
                    from_value,
                    to_value,
                } => {
                    if *axis != Axis::Y {
                        YDir::Const
                    } else if *tiling == TilingMode::ClampToEdge
                        && *from_coordinate < *to_coordinate
                        && from_value.is_finite()
                        && to_value.is_finite()
                        && (to_value - from_value).is_finite()
                    {
                        if from_value < to_value {
                            YDir::Inc
                        } else if from_value > to_value {
                            YDir::Dec
                        } else {
                            YDir::Const
                        }
                    } else {
                        YDir::None
                    }
                }
                Node::Slice { axis, input, .. } => {
                    if *axis == Axis::Y {
                        YDir::Const
                    } else {
                        y_mono[*input as usize]
                    }
                }
                Node::Cache(input) => y_mono[*input as usize],
                Node::Unary(UnaryKind::Negate, a) => ydir_flip(y_mono[*a as usize]),
                Node::BinaryConst(kind, other, c, value_is_left) => {
                    let d = y_mono[*other as usize];
                    if !c.is_finite() {
                        YDir::None
                    } else {
                        match (kind, *value_is_left) {
                            (BinaryKind::Add, _) => d,
                            (BinaryKind::Sub, false) => d,
                            (BinaryKind::Sub, true) => ydir_flip(d),
                            (BinaryKind::Mul, _) => {
                                if *c == 0.0 {
                                    // `0 * x` is a constant `0` only for
                                    // finite `x`: `0 * inf` / `0 * NaN` is
                                    // NaN, and a non-monotone `x` can be
                                    // finite at both endpoints yet non-finite
                                    // in between (e.g. division by a ramp
                                    // crossing zero). Claiming `Const` for a
                                    // `None` operand would prune on endpoints
                                    // that do not bound the interior. For a
                                    // monotone operand the finite-endpoint
                                    // checks at every consumer keep this
                                    // sound (finite endpoints of a monotone
                                    // node bound its interior).
                                    if d == YDir::None {
                                        YDir::None
                                    } else {
                                        YDir::Const
                                    }
                                } else if *c > 0.0 {
                                    d
                                } else {
                                    ydir_flip(d)
                                }
                            }
                            (BinaryKind::Div, false) => {
                                if *c == 0.0 {
                                    YDir::None
                                } else if *c > 0.0 {
                                    d
                                } else {
                                    ydir_flip(d)
                                }
                            }
                            (BinaryKind::Div, true) => YDir::None,
                            (BinaryKind::Min | BinaryKind::Max, _) => d,
                        }
                    }
                }
                Node::Binary(kind, a, b) => {
                    let (da, db) = (y_mono[*a as usize], y_mono[*b as usize]);
                    match kind {
                        BinaryKind::Add => ydir_combine(da, db),
                        BinaryKind::Sub => ydir_combine(da, ydir_flip(db)),
                        BinaryKind::Mul => {
                            // `Const * monotone` is monotone with a sign
                            // fixed only per column (`Any`); `Const * None`
                            // is NOT monotone — a non-monotone factor stays
                            // non-monotone under a non-zero constant scale,
                            // and a zero-valued constant factor still maps
                            // non-finite interior values to NaN. The old
                            // `Const || _ => Any` arm claimed endpoint
                            // bounding for exactly those interiors.
                            match (da, db) {
                                (YDir::Const, YDir::Const) => YDir::Const,
                                (YDir::Const, YDir::Inc | YDir::Dec | YDir::Any)
                                | (YDir::Inc | YDir::Dec | YDir::Any, YDir::Const) => {
                                    YDir::Any
                                }
                                _ => YDir::None,
                            }
                        }
                        BinaryKind::Div => {
                            // Symmetric to `Mul`: only a monotone numerator
                            // over a Y-constant denominator is monotone
                            // (`Any`, the denominator's sign being fixed per
                            // column). `None / Const` was previously claimed
                            // `Any`, which is unsound for the same reason.
                            match (da, db) {
                                (YDir::Const, YDir::Const) => YDir::Const,
                                (YDir::Inc | YDir::Dec | YDir::Any, YDir::Const) => {
                                    YDir::Any
                                }
                                _ => YDir::None,
                            }
                        }
                        BinaryKind::Min | BinaryKind::Max => ydir_combine(da, db),
                    }
                }
                Node::Clamp { input, min, max } => {
                    if min.is_finite() && max.is_finite() && min <= max {
                        y_mono[*input as usize]
                    } else {
                        YDir::None
                    }
                }
                _ => YDir::None,
            }
        };
        if !mono_finite[i] {
            y_mono[i] = YDir::None;
        }
    }
    BulkPlan { const_y, y_mono, point_safe }
}
use crate::mth;
use crate::random_state::{PrelimCache, PrelimLocalPages, RandomState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WrapKind {
    Identity,
    Interpolator(u16),
    CacheOnce(u16),
    UniformY(u16),
}

struct WrappedFn {
    df: DensityFunction,
    wraps: Vec<WrapKind>,
    root: u32,
}

/// `InterpolatedFunction.fillCell`'s value at in-cell `(in_x, in_y, in_z)` of one cell with corners `noiseXYZ`
/// (InterpolatedFunction): the z lerps, then the x lerps, then the step along y accumulated from the cell's
/// bottom (`value = v_0_ + valueStep * 0; value += valueStep` per block). The accumulation is what vanilla rounds with.
#[cfg(test)]
#[inline]
fn fill_cell_value(ip: &NoiseInterpolator, in_x: i32, in_y: i32, in_z: i32, xz_inv: f32, y_inv: f32) -> f32 {
    let az = in_z as f32 * xz_inv;
    let v00 = mth::lerp_f32(az, ip.noise000, ip.noise001);
    let v01 = mth::lerp_f32(az, ip.noise010, ip.noise011);
    let v10 = mth::lerp_f32(az, ip.noise100, ip.noise101);
    let v11 = mth::lerp_f32(az, ip.noise110, ip.noise111);
    let ax = in_x as f32 * xz_inv;
    let v_0 = mth::lerp_f32(ax, v00, v10);
    let v_1 = mth::lerp_f32(ax, v01, v11);
    let step = (v_1 - v_0) * y_inv;
    let mut value = v_0 + step * 0.0;
    for _ in 0..in_y {
        value += step;
    }
    value
}

/// 4×8 specialization of [`fill_interpolated_cell`], vectorized 16-wide (AVX-512)
/// or 8-wide (AVX2) across the 16 `(x, z)` lanes of each Y-slice. Strictly non-FMA
/// (`mul` + `add`) and preserves `-0.0` via `v_0 + step * 0.0` for bit-exact parity.
#[inline(always)]
fn fill_interpolated_cell_4x8(ip: &mut NoiseInterpolator) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_interpolated_cell_4x8_avx512(ip) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_interpolated_cell_4x8_avx2(ip) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                unsafe { fill_interpolated_cell_4x8_avx2(ip) };
                return;
            }
        }
    }
    #[allow(unreachable_code)]
    let dst = &mut ip.cell_values[..128];
    const AZ: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
    let mut v00 = [0.0f32; 4];
    let mut v01 = [0.0f32; 4];
    let mut v10 = [0.0f32; 4];
    let mut v11 = [0.0f32; 4];
    let (d00, d01, d10, d11) = (
        ip.noise001 - ip.noise000,
        ip.noise011 - ip.noise010,
        ip.noise101 - ip.noise100,
        ip.noise111 - ip.noise110,
    );
    for z in 0..4 {
        let az = AZ[z];
        v00[z] = ip.noise000 + az * d00;
        v01[z] = ip.noise010 + az * d01;
        v10[z] = ip.noise100 + az * d10;
        v11[z] = ip.noise110 + az * d11;
    }
    for x in 0..4usize {
        let ax = AZ[x];
        let mut val = [0.0f32; 4];
        let mut step = [0.0f32; 4];
        for z in 0..4 {
            let v_0 = v00[z] + ax * (v10[z] - v00[z]);
            let v_1 = v01[z] + ax * (v11[z] - v01[z]);
            let s = (v_1 - v_0) * 0.125f32;
            step[z] = s;
            val[z] = v_0 + s * 0.0;
        }
        let col_base = x * 4;
        for y in 0..8usize {
            let row = (7 - y) * 16 + col_base;
            dst[row..row + 4].copy_from_slice(&val);
            for z in 0..4 {
                val[z] += step[z];
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
#[inline]
unsafe fn fill_interpolated_cell_4x8_avx512(ip: &mut NoiseInterpolator) {
    use std::arch::x86_64::*;
    let dst = ip.cell_values.as_mut_ptr();
    // 16 lanes = [x=0 z=0..3, x=1 z=0..3, x=2 z=0..3, x=3 z=0..3].
    let az = _mm512_setr_ps(
        0.0, 0.25, 0.5, 0.75, 0.0, 0.25, 0.5, 0.75,
        0.0, 0.25, 0.5, 0.75, 0.0, 0.25, 0.5, 0.75,
    );
    let ax = _mm512_setr_ps(
        0.0, 0.0, 0.0, 0.0, 0.25, 0.25, 0.25, 0.25,
        0.5, 0.5, 0.5, 0.5, 0.75, 0.75, 0.75, 0.75,
    );
    let n000 = _mm512_set1_ps(ip.noise000);
    let n010 = _mm512_set1_ps(ip.noise010);
    let n100 = _mm512_set1_ps(ip.noise100);
    let n110 = _mm512_set1_ps(ip.noise110);
    let d00 = _mm512_set1_ps(ip.noise001 - ip.noise000);
    let d01 = _mm512_set1_ps(ip.noise011 - ip.noise010);
    let d10 = _mm512_set1_ps(ip.noise101 - ip.noise100);
    let d11 = _mm512_set1_ps(ip.noise111 - ip.noise110);

    let v00 = _mm512_add_ps(n000, _mm512_mul_ps(az, d00));
    let v01 = _mm512_add_ps(n010, _mm512_mul_ps(az, d01));
    let v10 = _mm512_add_ps(n100, _mm512_mul_ps(az, d10));
    let v11 = _mm512_add_ps(n110, _mm512_mul_ps(az, d11));

    let v_0 = _mm512_add_ps(v00, _mm512_mul_ps(ax, _mm512_sub_ps(v10, v00)));
    let v_1 = _mm512_add_ps(v01, _mm512_mul_ps(ax, _mm512_sub_ps(v11, v01)));
    let step = _mm512_mul_ps(_mm512_sub_ps(v_1, v_0), _mm512_set1_ps(0.125));
    let mut val = _mm512_add_ps(v_0, _mm512_mul_ps(step, _mm512_setzero_ps()));

    for y in 0..8usize {
        unsafe { _mm512_storeu_ps(dst.add((7 - y) * 16), val) };
        val = _mm512_add_ps(val, step);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn fill_interpolated_cell_4x8_avx2(ip: &mut NoiseInterpolator) {
    use std::arch::x86_64::*;
    let dst = ip.cell_values.as_mut_ptr();
    let az = _mm256_setr_ps(0.0, 0.25, 0.5, 0.75, 0.0, 0.25, 0.5, 0.75);
    let ax_lo = _mm256_setr_ps(0.0, 0.0, 0.0, 0.0, 0.25, 0.25, 0.25, 0.25);
    let ax_hi = _mm256_setr_ps(0.5, 0.5, 0.5, 0.5, 0.75, 0.75, 0.75, 0.75);
    let n000 = _mm256_set1_ps(ip.noise000);
    let n010 = _mm256_set1_ps(ip.noise010);
    let n100 = _mm256_set1_ps(ip.noise100);
    let n110 = _mm256_set1_ps(ip.noise110);
    let d00 = _mm256_set1_ps(ip.noise001 - ip.noise000);
    let d01 = _mm256_set1_ps(ip.noise011 - ip.noise010);
    let d10 = _mm256_set1_ps(ip.noise101 - ip.noise100);
    let d11 = _mm256_set1_ps(ip.noise111 - ip.noise110);

    let v00 = _mm256_add_ps(n000, _mm256_mul_ps(az, d00));
    let v01 = _mm256_add_ps(n010, _mm256_mul_ps(az, d01));
    let v10 = _mm256_add_ps(n100, _mm256_mul_ps(az, d10));
    let v11 = _mm256_add_ps(n110, _mm256_mul_ps(az, d11));
    let dv0 = _mm256_sub_ps(v10, v00);
    let dv1 = _mm256_sub_ps(v11, v01);
    let c125 = _mm256_set1_ps(0.125);
    let zero = _mm256_setzero_ps();

    let v_0_lo = _mm256_add_ps(v00, _mm256_mul_ps(ax_lo, dv0));
    let v_1_lo = _mm256_add_ps(v01, _mm256_mul_ps(ax_lo, dv1));
    let step_lo = _mm256_mul_ps(_mm256_sub_ps(v_1_lo, v_0_lo), c125);
    let mut val_lo = _mm256_add_ps(v_0_lo, _mm256_mul_ps(step_lo, zero));

    let v_0_hi = _mm256_add_ps(v00, _mm256_mul_ps(ax_hi, dv0));
    let v_1_hi = _mm256_add_ps(v01, _mm256_mul_ps(ax_hi, dv1));
    let step_hi = _mm256_mul_ps(_mm256_sub_ps(v_1_hi, v_0_hi), c125);
    let mut val_hi = _mm256_add_ps(v_0_hi, _mm256_mul_ps(step_hi, zero));

    for y in 0..8usize {
        let row = (7 - y) * 16;
        unsafe {
            _mm256_storeu_ps(dst.add(row), val_lo);
            _mm256_storeu_ps(dst.add(row + 8), val_hi);
        }
        val_lo = _mm256_add_ps(val_lo, step_lo);
        val_hi = _mm256_add_ps(val_hi, step_hi);
    }
}

fn fill_interpolated_cell(ip: &mut NoiseInterpolator, width: i32, height: i32) {
    if width == 4 && height == 8 {
        fill_interpolated_cell_4x8(ip);
        return;
    }
    let xz_inv = 1.0f32 / width as f32;
    let y_inv = 1.0f32 / height as f32;
    for z in 0..width {
        let az = z as f32 * xz_inv;
        let v00 = mth::lerp_f32(az, ip.noise000, ip.noise001);
        let v01 = mth::lerp_f32(az, ip.noise010, ip.noise011);
        let v10 = mth::lerp_f32(az, ip.noise100, ip.noise101);
        let v11 = mth::lerp_f32(az, ip.noise110, ip.noise111);
        for x in 0..width {
            let ax = x as f32 * xz_inv;
            let v_0 = mth::lerp_f32(ax, v00, v10);
            let v_1 = mth::lerp_f32(ax, v01, v11);
            let step = (v_1 - v_0) * y_inv;
            let mut value = v_0 + step * 0.0;
            for y in 0..height {
                ip.cell_values[(((height - 1 - y) * width + x) * width + z) as usize] = value;
                value += step;
            }
        }
    }
}

struct NoiseInterpolator {
    fn_i: usize,
    inner: u32,
    // Z-major, with cell_count_y + 1 samples per column.
    slice0: Vec<f32>,
    slice1: Vec<f32>,
    noise000: f32,
    noise001: f32,
    noise100: f32,
    noise101: f32,
    noise010: f32,
    noise011: f32,
    noise110: f32,
    noise111: f32,
    cell_values: Vec<f32>,
}

struct CacheOnce {
    #[allow(dead_code)]
    fn_i: usize,
    inner: u32,
    last_counter: i64,
    last_array_counter: i64,
    last_value: f32,
    last_array: Vec<f32>,
    /// Bitmask of Y-indices populated in `last_array` for `last_array_counter` (`EG2`).
    cached_mask: u64,
}

struct UniformY {
    last: Option<((i32, i32), f32)>,
    /// Precomputed 5×5 chunk-corner grid (`FG5`: `x_idx * 5 + z_idx`) when unblended `cell_count_xz == 4`.
    grid: Option<([f32; 25], i32, i32, i32)>,
}

/// Zero-asset runtime `RangeChoice` interpolator pruning plan (`FG2`):
/// when `final_density` gates a set of interpolators (`guarded_mask`, e.g., Overworld
/// noodle cave thickness/ridge_a/ridge_b) strictly inside `when_out_of_range` of a
/// `RangeChoice(ip_toggle, min_inc..max_exc, const, ...)` whose `when_in_range` uses
/// no interpolators, we pre-evaluate `ip_toggle`'s 5×5×ny grid once and skip computing
/// all dead corners of the guarded interpolators (and skip their `fill_interpolated_cell`).
struct RangeGuardPlan {
    toggle_ip: usize,
    min_inc: f32,
    max_exc: f32,
    guarded_mask: u64,
    toggle_grid: Vec<f32>,
    nx: usize,
    nz: usize,
    ny: usize,
    populated: bool,
}

struct CacheAllInCell {
    fn_i: usize,
    inner: u32,
    values: Vec<f32>,
    /// [`cell_fillable`]: the subtree may be evaluated node-major over the whole cell.
    fillable: bool,
}

/// The blend of a chunk whose blender is not empty (`NoiseChunk`): the blender and its
/// alpha/offset buffer over the chunk volume. `NoiseInterp.blend` is `None` for every other chunk, so the
/// unblended path only pays one branch.
struct BlendState {
    blender: Blender,
    output: BlendOutput,
}

/// Mutable interpolation / cache state (`NoiseChunk`).
struct NoiseInterp {
    /// `Blender.CONTEXT_KEY` with its `ALPHA_KEY`/`OFFSET_KEY` samplers; `None` = empty blender.
    blend: Option<Box<BlendState>>,
    interpolators: Vec<NoiseInterpolator>,
    cell_caches: Vec<CacheAllInCell>,
    cache_once: Vec<CacheOnce>,
    uniform_y: Vec<UniformY>,
    // One temporary column per live RHS in a nested array addition.
    add_scratch: Vec<Vec<f32>>,
    interpolating: bool,
    filling_cell: bool,
    cell_start_block_x: i32,
    cell_start_block_y: i32,
    cell_start_block_z: i32,
    in_cell_x: i32,
    in_cell_y: i32,
    in_cell_z: i32,
    /// Flat cell-buffer offset of the latest [`NoiseChunk::update_for_z`].
    cell_index: usize,
    interpolation_counter: i64,
    array_interpolation_counter: i64,
    array_index: i32,
    cell_width: i32,
    cell_height: i32,
    cell_count_xz: i32,
    cell_count_y: i32,
    cell_noise_min_y: i32,
    first_cell_x: i32,
    first_cell_z: i32,
    /// Chunk-local 4×4 front of spatial [`PrelimCache`] pages: pinned pages
    /// read their lazy `OnceLock`/atomic cells with no shard lock or `Arc`
    /// clone.
    prelim_window: PrelimLocalPages,
    /// Bulk-column plans registered by [`wrap_df`], keyed by
    /// [`bulk_plan_key`]; fills look them up through `bulk_plan_memo`.
    /// Plans are `Arc`s shared with the `RandomState`-owned
    /// [`BulkPlanCache`], so registering a wrap clones an `Arc`, not the
    /// per-node plan vectors.
    bulk_plans: Vec<(BulkPlanKey, std::sync::Arc<BulkPlan>)>,
    bulk_plan_memo: Option<(BulkPlanKey, usize)>,
    /// Cross-chunk plan cache shared with every chunk of the same
    /// `RandomState` (see [`BulkPlanCache`]).
    bulk_plan_cache: std::sync::Arc<BulkPlanCache>,
    /// The in-cell offsets of a cell's points in `select_cell_yz`'s order ([`cell_point_order`]).
    cell_points: std::borrow::Cow<'static, [[i32; 3]]>,
    /// Per-column hoisted 3D `NoiseStackColumn` & `BlendedNoiseColumn` caches for runtime
    /// point-evaluated nodes (`Min`/`Max`/`Mul`/`fill_directly`), reset when `(x, z)` changes.
    col_cache_xz: (i32, i32),
    col_noises: Vec<((u32, u64), crate::synth263::NoiseStackColumn)>,
    col_blended: Vec<(u32, crate::synth263::BlendedNoiseColumn)>,
}

#[cfg(feature = "vanilla-aot")]
struct AotOverworldChunkSlices {
    ny: usize,
    s0: Vec<f32>,
    s1: Vec<f32>,
    s2: Vec<f32>,
    s3: Vec<f32>,
    s4: Vec<f32>,
}

#[cfg(feature = "vanilla-aot")]
thread_local! {
    static AOT_CHUNK_SLICES_TLS: std::cell::RefCell<Option<Box<AotOverworldChunkSlices>>> =
        const { std::cell::RefCell::new(None) };
}

/// `NoiseChunk` (`NoiseChunk`).
pub struct NoiseChunk {
    interp: NoiseInterp,
    fns: Vec<WrappedFn>,
    /// Unwrapped `chunk_surface_level`: neither `prelim_eval` nor `chunk_surface_level`
    /// uses `NoiseInterp` wrappers, so keeping it unwrapped avoids registering a dead
    /// `NoiseInterpolator` that `fill_slice` would evaluate 1,225 times per chunk.
    prelim_df: DensityFunction,
    /// Optional vanilla 26.3 Overworld AOT noise table (active when unblended 4x8).
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<std::sync::Arc<crate::random_state::OverworldAotNoises>>,
    /// Precomputed chunk-wide pruned AOT slices (`5 × 5 × ny`), dropped on `stop_interpolation`.
    #[cfg(feature = "vanilla-aot")]
    aot_chunk_slices: Option<Box<AotOverworldChunkSlices>>,
    /// Optional vanilla 26.3 Nether AOT noise table (active when unblended 4x8).
    #[cfg(feature = "vanilla-aot")]
    aot_nether: Option<std::sync::Arc<crate::random_state::NetherAotNoises>>,
    /// When `Some(u)`, the currently selected cell has uniform `final_density == u`
    /// across all blocks, allowing `fill_selected_cell_fast` to skip scanning `vals`.
    aot_cell_uniform: Option<f32>,
    /// Block Y strictly above which all-air sky cells may skip exact cave noise evaluation
    /// during `fill_into` (`i32::MAX` for exact float-observing callers/tests).
    sky_prune_above_y: i32,
    aquifer: Aquifer,
    full_cache: usize,
    /// `NoiseGeneratorSettings.defaultBlock` (`iterateNoiseColumn`'s fallback
    /// when the aquifer has no substance).
    default_block: BlockState,
    /// `(fn index, root)` of the wrapped `final_density` field, for the
    /// direct volume scan (`NoiseBasedChunkGenerator.iterateNoiseColumn`).
    final_field: (usize, u32),
    /// Direct `(fn_i, noise_idx, xz_scale, y_scale)` bindings for pure unshifted
    /// `Node::Noise` aquifer channels `[Barrier, Floodedness, Spread, Lava]`.
    direct_aquifer_noises: [Option<(usize, u32, f64, f64)>; 4],
    prelim_cache: std::sync::Arc<PrelimCache>,
    /// Optional zero-asset runtime `RangeChoice` interpolator pruning plan (`FG2`).
    range_guard: Option<RangeGuardPlan>,
    /// Whether the 25-corner 2D `y_inv` pre-pass (`FG5`) has populated `final_fn`'s `UniformY` grids.
    yinv_prepassed: bool,
    /// The chunk's block box (`NoiseChunk.volume()`).
    volume: SampleVolume,
    /// `MaterialRuleContext.preliminarySurfaceBuffer` (`MaterialRuleContext`):
    /// `chunk_surface_level` over `volume`'s columns, row-major `[z][x]`, filled on first use.
    surface_levels: Option<Vec<f32>>,
    /// The final density of the last [`NoiseChunk::get_interpolated_state`] call, before the aquifer.
    last_density: f32,
}

fn column_as_long(x: i32, z: i32) -> i64 {
    // ColumnPos.asLong (`ColumnPos`)
    (x as u32 as i64) | ((z as u32 as i64) << 32)
}

impl NoiseInterp {
    fn bulk_plan(
        &mut self,
        df: &DensityFunction,
        wraps: &[WrapKind],
    ) -> Option<&BulkPlan> {
        let key = bulk_plan_key(df, wraps);
        if let Some((memo_key, index)) = self.bulk_plan_memo && memo_key == key {
            return Some(self.bulk_plans[index].1.as_ref());
        }
        // Reverse scan: if a dropped `WrappedFn`'s allocations were recycled
        // for a newer wrap, its stale entry must not shadow the live one.
        // (Within a chunk every registered wrap outlives the chunk, so keys
        // are unique there.)
        let index = self.bulk_plans.iter().rposition(|(k, _)| *k == key)?;
        self.bulk_plan_memo = Some((key, index));
        Some(self.bulk_plans[index].1.as_ref())
    }

    fn ctx(&self) -> FunctionContext {
        FunctionContext {
            x: self.cell_start_block_x + self.in_cell_x,
            y: self.cell_start_block_y + self.in_cell_y,
            z: self.cell_start_block_z + self.in_cell_z,
        }
    }
}

fn eval_wrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    match wraps[idx as usize] {
        WrapKind::Identity => eval_unwrapped(parts, df, wraps, idx, ctx),
        WrapKind::Interpolator(i) => interp_compute(parts, i as usize),
        WrapKind::CacheOnce(i) => cache_once_compute(parts, df, wraps, i as usize, ctx),
        WrapKind::UniformY(i) => uniform_y_compute(parts, df, wraps, i as usize, idx, ctx),
    }
}

fn eval_unwrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    if parts.blend.is_some() {
        if let Some(v) = blend_point(parts, df, wraps, idx, ctx) {
            return v;
        }
    }
    // Hoist 3D `Noise` and `OldBlendedNoise` XZ column state across Y evaluations in the same
    // `(ctx.x, ctx.z)` column (matches `vanilla-aot`'s `ncols` / `blended_col` hoisting).
    match df.node(idx) {
        Node::Noise {
            noise,
            xz_scale,
            y_scale,
            shift_x: None,
            shift_z: None,
        } if *y_scale != 0.0 => {
            if parts.col_cache_xz != (ctx.x, ctx.z) {
                parts.col_cache_xz = (ctx.x, ctx.z);
                parts.col_noises.clear();
                parts.col_blended.clear();
            }
            let key = (*noise, xz_scale.to_bits());
            let stack = df.noise_stack(*noise);
            let pos = match parts.col_noises.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    let i = parts.col_noises.len();
                    parts.col_noises.push((
                        key,
                        stack.column(ctx.x as f64 * *xz_scale + 0.0, ctx.z as f64 * *xz_scale + 0.0),
                    ));
                    i
                }
            };
            return stack.get_in_column(&parts.col_noises[pos].1, ctx.y as f64 * *y_scale);
        }
        Node::OldBlendedNoise(b_idx) => {
            if parts.col_cache_xz != (ctx.x, ctx.z) {
                parts.col_cache_xz = (ctx.x, ctx.z);
                parts.col_noises.clear();
                parts.col_blended.clear();
            }
            let (blended, fbm) = df.blended_noise(*b_idx);
            let pos = match parts.col_blended.iter().position(|(k, _)| *k == *b_idx) {
                Some(i) => i,
                None => {
                    let i = parts.col_blended.len();
                    parts.col_blended.push((*b_idx, blended.column(fbm, ctx.x, ctx.z)));
                    i
                }
            };
            return blended.compute_in_column(fbm, &mut parts.col_blended[pos].1, ctx.y);
        }
        _ => {}
    }
    df.eval_node(idx, ctx, &mut |child, point| eval_wrapped(parts, df, wraps, child, point))
}

/// `SliceFunction.YSampler` plus `SamplerContext.sampleValueCached`
/// (`SliceFunction`,
/// `SamplerContext`):
/// remove the unused Y axis before caching the column's point value.
fn uniform_y_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    slot: usize,
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    if let Some((ref grid, ox, oz, step)) = parts.uniform_y[slot].grid {
        let dx = ctx.x - ox;
        let dz = ctx.z - oz;
        let mask = step - 1;
        if (dx | dz) >= 0 && ((dx | dz) & mask) == 0 {
            let gx = (dx / step) as usize;
            let gz = (dz / step) as usize;
            if gx < 5 && gz < 5 {
                return grid[gx * 5 + gz];
            }
        }
    }
    let key = (ctx.x, ctx.z);
    if let Some((last, value)) = parts.uniform_y[slot].last {
        if last == key && !value.is_nan() {
            return value;
        }
    }
    let ctx = FunctionContext::new(ctx.x, 0, ctx.z);
    // A sliced point is not the current entry of a previously filled Y
    // array. Give its remaining 3D cache descendants a fresh point counter
    // and suppress array-index reuse while evaluating the normalized point.
    parts.interpolation_counter += 1;
    let array_index = std::mem::replace(&mut parts.array_index, -1);
    let value = eval_unwrapped(parts, df, wraps, idx, ctx);
    parts.array_index = array_index;
    parts.uniform_y[slot].last = Some((key, value));
    value
}

/// The blend nodes at one point, for a chunk with a blender: `BlendAlpha`/`BlendOffset` read the buffer
/// at the block column, `BlendDensity` blends its input at the block (`BlendDensityFunction:
/// 40-60`). `None` for every other node, so the caller evaluates it as before.
fn blend_point(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, ctx: FunctionContext) -> Option<f32> {
    match df.node(idx) {
        Node::BlendAlpha => {
            let st = parts.blend.as_deref()?;
            Some(st.output.alpha(&st.blender, ctx.x, ctx.z))
        }
        Node::BlendOffset => {
            let st = parts.blend.as_deref()?;
            Some(st.output.offset(&st.blender, ctx.x, ctx.z))
        }
        Node::BlendDensity(inner) => {
            let inner = *inner;
            let input = eval_wrapped(parts, df, wraps, inner, ctx);
            let st = parts.blend.as_deref()?;
            Some(st.blender.blend_density(ctx.x, ctx.y, ctx.z, input))
        }
        _ => None,
    }
}

/// [`blend_point`] over one y-slice of `out` (the fill form of the blend nodes). Returns `false` when
/// `idx` is not a blend node.
fn blend_fill(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, out: &mut [f32]) -> bool {
    match df.node(idx) {
        Node::BlendAlpha | Node::BlendOffset => {
            for i in 0..out.len() {
                let ctx = slice_for_index(parts, i as i32);
                out[i] = blend_point(parts, df, wraps, idx, ctx).unwrap_or(0.0);
            }
            true
        }
        Node::BlendDensity(inner) => {
            let inner = *inner;
            fill_wrapped(parts, df, wraps, inner, out);
            for i in 0..out.len() {
                let ctx = slice_for_index(parts, i as i32);
                if let Some(st) = parts.blend.as_deref() {
                    out[i] = st.blender.blend_density(ctx.x, ctx.y, ctx.z, out[i]);
                }
            }
            true
        }
        _ => false,
    }
}

/// Point-evaluate `input` at column Y-index `y_idx` (the `slice_for_index`
/// state-setting point evals already used by the fallbacks).
fn eval_at_y_index(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    input: u32,
    y_idx: i32,
) -> f32 {
    let ctx = slice_for_index(parts, y_idx);
    eval_wrapped(parts, df, wraps, input, ctx)
}

/// Endpoint values `(v_lo, v_hi)` of a structurally Y-monotone input over
/// the sorted masked Y-indices `active`, or `None` when pruning is not
/// eligible (blended chunk, non-monotone or non-point-safe input, or a
/// non-finite endpoint). Monotonicity makes the endpoints bound every
/// intermediate active value, so branch selection from the range is exact.
/// Callers on the straddling path reuse these values instead of
/// re-evaluating the endpoints inside a column fill.
fn masked_y_endpoint_range(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    input: u32,
    active: &[u8],
) -> Option<(f32, f32)> {
    if parts.blend.is_some() || active.is_empty() {
        return None;
    }
    let plan = parts.bulk_plan(df, wraps)?;
    if plan.y_mono[input as usize] == YDir::None || !plan.point_safe[input as usize] {
        return None;
    }
    let lo = active[0];
    let hi = *active.last().unwrap();
    let v_lo = eval_at_y_index(parts, df, wraps, input, lo as i32);
    let v_hi = if hi == lo {
        v_lo
    } else {
        eval_at_y_index(parts, df, wraps, input, hi as i32)
    };
    (v_lo.is_finite() && v_hi.is_finite()).then_some((v_lo, v_hi))
}

fn slice_for_index(parts: &mut NoiseInterp, cell_y_index: i32) -> FunctionContext {
    parts.cell_start_block_y = (cell_y_index + parts.cell_noise_min_y) * parts.cell_height;
    parts.interpolation_counter += 1;
    parts.in_cell_y = 0;
    parts.array_index = cell_y_index;
    parts.ctx()
}

fn fill_directly(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, out: &mut [f32]) {
    for y in 0..out.len() as i32 {
        let ctx = slice_for_index(parts, y);
        out[y as usize] = eval_wrapped(parts, df, wraps, idx, ctx);
    }
}

const ALL_64_YS: [u8; 64] = {
    let mut a = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        a[i] = i as u8;
        i += 1;
    }
    a
};

fn fill_wrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    out: &mut [f32],
) {
    if out.len() <= 64 {
        fill_wrapped_masked(parts, df, wraps, idx, &ALL_64_YS[..out.len()], out);
        return;
    }
    match wraps[idx as usize] {
        WrapKind::Identity => fill_identity(parts, df, wraps, idx, out),
        WrapKind::UniformY(i) => {
            let ctx = parts.ctx();
            let value = uniform_y_compute(parts, df, wraps, i as usize, idx, ctx);
            out.fill(value);
        }
        WrapKind::Interpolator(i) => {
            if parts.filling_cell {
                fill_directly(parts, df, wraps, idx, out);
            } else {
                let inner = parts.interpolators[i as usize].inner;
                fill_wrapped(parts, df, wraps, inner, out);
            }
        }
        WrapKind::CacheOnce(i) => {
            let i = i as usize;
            let cache = &parts.cache_once[i];
            if cache.last_array_counter == parts.array_interpolation_counter
                && cache.last_array.len() == out.len()
                && cache.cached_mask == u64::MAX
            {
                out.copy_from_slice(&cache.last_array);
                return;
            }
            let inner = parts.cache_once[i].inner;
            fill_wrapped(parts, df, wraps, inner, out);
            let cache = &mut parts.cache_once[i];
            cache.last_array.clear();
            cache.last_array.extend_from_slice(out);
            cache.last_array_counter = parts.array_interpolation_counter;
            cache.cached_mask = u64::MAX;
        }
    }
}

/// Masked column-SIMD evaluator (`EG2`): evaluates `idx` ONLY at the active Y indices
/// in `active` (`out.len() <= 64`), propagating active Y-subsets through `Min`, `Max`,
/// `Mul`, `Div`, `RangeChoice`, `IntervalSelect`, `Lerp`, and `CacheOnce` (`u64` bitmask)
/// so every nested 3D `Noise` and `OldBlendedNoise` stays in 16-wide AVX-512 / 8-wide AVX2
/// SoA kernels instead of falling back to point-by-point `eval_unwrapped`.
fn fill_wrapped_masked(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    active: &[u8],
    out: &mut [f32],
) {
    if active.is_empty() {
        return;
    }
    match wraps[idx as usize] {
        WrapKind::Identity => fill_identity_masked(parts, df, wraps, idx, active, out),
        WrapKind::UniformY(i) => {
            let ctx = parts.ctx();
            let value = uniform_y_compute(parts, df, wraps, i as usize, idx, ctx);
            if active.len() == out.len() {
                out.fill(value);
            } else {
                for &y in active {
                    out[y as usize] = value;
                }
            }
        }
        WrapKind::Interpolator(i) => {
            if parts.filling_cell {
                for &y in active {
                    let ctx = slice_for_index(parts, y as i32);
                    out[y as usize] = eval_wrapped(parts, df, wraps, idx, ctx);
                }
            } else {
                let inner = parts.interpolators[i as usize].inner;
                fill_wrapped_masked(parts, df, wraps, inner, active, out);
            }
        }
        WrapKind::CacheOnce(i) => {
            let i = i as usize;
            let len = out.len();
            let counter = parts.array_interpolation_counter;
            if parts.cache_once[i].last_array_counter != counter
                || parts.cache_once[i].last_array.len() != len
            {
                parts.cache_once[i].last_array.resize(len, 0.0);
                parts.cache_once[i].cached_mask = 0;
                parts.cache_once[i].last_array_counter = counter;
            }
            let mask = parts.cache_once[i].cached_mask;
            let mut missing = [0u8; 64];
            let mut mlen = 0usize;
            for &y in active {
                if ((mask >> y) & 1) == 0 {
                    missing[mlen] = y;
                    mlen += 1;
                }
            }
            if mlen > 0 {
                let inner = parts.cache_once[i].inner;
                let mut arr = std::mem::take(&mut parts.cache_once[i].last_array);
                fill_wrapped_masked(parts, df, wraps, inner, &missing[..mlen], &mut arr);
                let mut added_mask = 0u64;
                for &y in &missing[..mlen] {
                    added_mask |= 1u64 << y;
                }
                let cache = &mut parts.cache_once[i];
                cache.last_array = arr;
                cache.cached_mask |= added_mask;
            }
            let arr = &parts.cache_once[i].last_array;
            if active.len() == len {
                out.copy_from_slice(arr);
            } else {
                for &y in active {
                    out[y as usize] = arr[y as usize];
                }
            }
        }
    }
}

fn fill_identity_masked(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    active: &[u8],
    out: &mut [f32],
) {
    // Axis-aware specialization: a Y-invariant, identity-wrapped subtree
    // (no blend/beardifier/interpolated nodes by plan construction) has one
    // value for the whole column; evaluate it once at the first active Y.
    if active.len() >= 2 {
        if let Some(plan) = parts.bulk_plan(df, wraps) {
            if plan.const_y[idx as usize] {
                let ctx = slice_for_index(parts, active[0] as i32);
                let v = eval_wrapped(parts, df, wraps, idx, ctx);
                for &y in active {
                    out[y as usize] = v;
                }
                return;
            }
        }
    }
    if parts.blend.is_some() {
        match df.node(idx) {
            Node::BlendAlpha | Node::BlendOffset => {
                for &y in active {
                    let ctx = slice_for_index(parts, y as i32);
                    out[y as usize] = blend_point(parts, df, wraps, idx, ctx).unwrap_or(0.0);
                }
                return;
            }
            Node::BlendDensity(inner) => {
                let inner = *inner;
                fill_wrapped_masked(parts, df, wraps, inner, active, out);
                for &y in active {
                    let ctx = slice_for_index(parts, y as i32);
                    if let Some(st) = parts.blend.as_deref() {
                        out[y as usize] = st.blender.blend_density(ctx.x, ctx.y, ctx.z, out[y as usize]);
                    }
                }
                return;
            }
            _ => {}
        }
    }
    let full = active.len() == out.len();
    match df.node(idx) {
        Node::Constant(v) => {
            if full {
                out.fill(*v);
            } else {
                for &y in active {
                    out[y as usize] = *v;
                }
            }
        }
        Node::BlendAlpha => {
            if full {
                out.fill(1.0);
            } else {
                for &y in active {
                    out[y as usize] = 1.0;
                }
            }
        }
        Node::BlendOffset => {
            if full {
                out.fill(0.0);
            } else {
                for &y in active {
                    out[y as usize] = 0.0;
                }
            }
        }
        Node::Beardifier => match df.beardifier() {
            None => {
                if full {
                    out.fill(0.0);
                } else {
                    for &y in active {
                        out[y as usize] = 0.0;
                    }
                }
            }
            Some(b) => {
                let bx = parts.cell_start_block_x + parts.in_cell_x;
                let bz = parts.cell_start_block_z + parts.in_cell_z;
                let min_y = (active[0] as i32 + parts.cell_noise_min_y) * parts.cell_height;
                let max_y = (*active.last().unwrap() as i32 + parts.cell_noise_min_y) * parts.cell_height;
                if !b.overlaps_box(bx, min_y, bz, bx, max_y, bz) {
                    if full {
                        out.fill(0.0);
                    } else {
                        for &y in active {
                            out[y as usize] = 0.0;
                        }
                    }
                } else {
                    for &y in active {
                        let by = (y as i32 + parts.cell_noise_min_y) * parts.cell_height;
                        out[y as usize] = b.compute(bx, by, bz) as f32;
                    }
                }
            }
        },
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => {
            let (axis, tiling, from_c, to_c, from_v, to_v) = (
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
            );
            let bx = parts.cell_start_block_x + parts.in_cell_x;
            let bz = parts.cell_start_block_z + parts.in_cell_z;
            let (min_y, ch) = (parts.cell_noise_min_y, parts.cell_height);
            for &y in active {
                let by = (y as i32 + min_y) * ch;
                out[y as usize] = crate::density::gradient_at(
                    axis,
                    tiling,
                    from_c,
                    to_c,
                    from_v,
                    to_v,
                    FunctionContext::new(bx, by, bz),
                );
            }
        }
        Node::Binary(kind, a, b) => {
            let (kind, a, b) = (*kind, *a, *b);
            fill_wrapped_masked(parts, df, wraps, a, active, out);
            match kind {
                BinaryKind::Add | BinaryKind::Sub => {
                    let mut rhs = take_scratch(parts, out.len());
                    fill_wrapped_masked(parts, df, wraps, b, active, &mut rhs);
                    if kind == BinaryKind::Add {
                        if full {
                            for (o, &r) in out.iter_mut().zip(&rhs) {
                                *o += r;
                            }
                        } else {
                            for &y in active {
                                out[y as usize] += rhs[y as usize];
                            }
                        }
                    } else if full {
                        for (o, &r) in out.iter_mut().zip(&rhs) {
                            *o -= r;
                        }
                    } else {
                        for &y in active {
                            out[y as usize] -= rhs[y as usize];
                        }
                    }
                    give_back(parts, rhs);
                }
                BinaryKind::Min => {
                    let min_b = df.min_value(b);
                    let mut rhs_act = [0u8; 64];
                    let mut rlen = 0usize;
                    for &y in active {
                        if out[y as usize] > min_b {
                            rhs_act[rlen] = y;
                            rlen += 1;
                        }
                    }
                    if rlen > 0 {
                        let mut rhs = [0.0f32; 64];
                        fill_wrapped_masked(parts, df, wraps, b, &rhs_act[..rlen], &mut rhs[..out.len()]);
                        for &y in &rhs_act[..rlen] {
                            let yi = y as usize;
                            out[yi] = out[yi].min(rhs[yi]);
                        }
                    }
                }
                BinaryKind::Max => {
                    let max_b = df.max_value(b);
                    let mut rhs_act = [0u8; 64];
                    let mut rlen = 0usize;
                    for &y in active {
                        if out[y as usize] < max_b {
                            rhs_act[rlen] = y;
                            rlen += 1;
                        }
                    }
                    if rlen > 0 {
                        let mut rhs = [0.0f32; 64];
                        fill_wrapped_masked(parts, df, wraps, b, &rhs_act[..rlen], &mut rhs[..out.len()]);
                        for &y in &rhs_act[..rlen] {
                            let yi = y as usize;
                            out[yi] = out[yi].max(rhs[yi]);
                        }
                    }
                }
                BinaryKind::Mul | BinaryKind::Div => {
                    let mut rhs_act = [0u8; 64];
                    let mut rlen = 0usize;
                    for &y in active {
                        let yi = y as usize;
                        if out[yi] == 0.0 {
                            out[yi] = 0.0;
                        } else {
                            rhs_act[rlen] = y;
                            rlen += 1;
                        }
                    }
                    if rlen > 0 {
                        let mut rhs = [0.0f32; 64];
                        fill_wrapped_masked(parts, df, wraps, b, &rhs_act[..rlen], &mut rhs[..out.len()]);
                        if kind == BinaryKind::Mul {
                            for &y in &rhs_act[..rlen] {
                                let yi = y as usize;
                                out[yi] *= rhs[yi];
                            }
                        } else {
                            for &y in &rhs_act[..rlen] {
                                let yi = y as usize;
                                out[yi] /= rhs[yi];
                            }
                        }
                    }
                }
            }
        }
        Node::BinaryConst(kind, other, c, value_is_left) => {
            let (kind, other, c, value_is_left) = (*kind, *other, *c, *value_is_left);
            fill_wrapped_masked(parts, df, wraps, other, active, out);
            match (kind, value_is_left) {
                (BinaryKind::Add, true) => {
                    for &y in active {
                        out[y as usize] = c + out[y as usize];
                    }
                }
                (BinaryKind::Add, false) => {
                    for &y in active {
                        out[y as usize] += c;
                    }
                }
                (BinaryKind::Sub, true) => {
                    for &y in active {
                        out[y as usize] = c - out[y as usize];
                    }
                }
                (BinaryKind::Sub, false) => {
                    for &y in active {
                        out[y as usize] -= c;
                    }
                }
                (BinaryKind::Mul, true) => {
                    if c == 0.0 {
                        for &y in active {
                            out[y as usize] = 0.0;
                        }
                    } else {
                        for &y in active {
                            out[y as usize] = c * out[y as usize];
                        }
                    }
                }
                (BinaryKind::Mul, false) => {
                    for &y in active {
                        let yi = y as usize;
                        let v = out[yi];
                        out[yi] = if v == 0.0 { 0.0 } else { v * c };
                    }
                }
                (BinaryKind::Div, true) => {
                    if c == 0.0 {
                        for &y in active {
                            out[y as usize] = 0.0;
                        }
                    } else {
                        for &y in active {
                            out[y as usize] = c / out[y as usize];
                        }
                    }
                }
                (BinaryKind::Div, false) => {
                    for &y in active {
                        let yi = y as usize;
                        let v = out[yi];
                        out[yi] = if v == 0.0 { 0.0 } else { v / c };
                    }
                }
                (BinaryKind::Min, true) => {
                    for &y in active {
                        out[y as usize] = c.min(out[y as usize]);
                    }
                }
                (BinaryKind::Min, false) => {
                    for &y in active {
                        out[y as usize] = out[y as usize].min(c);
                    }
                }
                (BinaryKind::Max, true) => {
                    for &y in active {
                        out[y as usize] = c.max(out[y as usize]);
                    }
                }
                (BinaryKind::Max, false) => {
                    for &y in active {
                        out[y as usize] = out[y as usize].max(c);
                    }
                }
            }
        }
        Node::Unary(kind, a) => {
            let (kind, a) = (*kind, *a);
            fill_wrapped_masked(parts, df, wraps, a, active, out);
            for &y in active {
                out[y as usize] = kind.apply(out[y as usize]);
            }
        }
        Node::Clamp { input, min, max } => {
            let (input, min, max) = (*input, *min, *max);
            fill_wrapped_masked(parts, df, wraps, input, active, out);
            for &y in active {
                out[y as usize] = mth::clamp_f32(out[y as usize], min, max);
            }
        }
        Node::Round { kind, input, multiple } => {
            let (kind, input, multiple) = (*kind, *input, *multiple);
            fill_wrapped_masked(parts, df, wraps, input, active, out);
            let mut mbuf = [0.0f32; 64];
            fill_wrapped_masked(parts, df, wraps, multiple, active, &mut mbuf[..out.len()]);
            for &y in active {
                let yi = y as usize;
                let m = mbuf[yi];
                if m != 0.0 {
                    out[yi] = kind.round_to_integer(out[yi] / m) * m;
                }
            }
        }
        Node::Lerp { alpha, first, second } => {
            let (alpha, first, second) = (*alpha, *first, *second);
            let mut abuf = [0.0f32; 64];
            fill_wrapped_masked(parts, df, wraps, alpha, active, &mut abuf[..out.len()]);
            let mut act1 = [0u8; 64];
            let mut len1 = 0usize;
            let mut act2 = [0u8; 64];
            let mut len2 = 0usize;
            for &y in active {
                let a = abuf[y as usize];
                if a != 1.0 {
                    act1[len1] = y;
                    len1 += 1;
                }
                if a != 0.0 {
                    act2[len2] = y;
                    len2 += 1;
                }
            }
            if len1 > 0 {
                fill_wrapped_masked(parts, df, wraps, first, &act1[..len1], out);
            }
            if len2 > 0 {
                let mut sbuf = [0.0f32; 64];
                fill_wrapped_masked(parts, df, wraps, second, &act2[..len2], &mut sbuf[..out.len()]);
                for &y in &act2[..len2] {
                    let yi = y as usize;
                    let a = abuf[yi];
                    out[yi] = if a == 1.0 {
                        sbuf[yi]
                    } else {
                        mth::lerp_f32(a, out[yi], sbuf[yi])
                    };
                }
            }
        }
        Node::BlendDensity(inner) | Node::Cache(inner) | Node::Interpolated { input: inner, .. } => {
            let inner = *inner;
            fill_wrapped_masked(parts, df, wraps, inner, active, out);
        }
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => {
            let (input, min, max, in_range, out_range) = (
                *input,
                *min_inclusive,
                *max_exclusive,
                *when_in_range,
                *when_out_of_range,
            );
            // Generalized height-range pruning: a Y-monotone input whose
            // endpoint range over the active Ys lies wholly inside (or
            // wholly outside) the choice interval selects one branch for
            // the entire masked column.
            let endpoints = masked_y_endpoint_range(parts, df, wraps, input, active);
            if let Some((v_lo, v_hi)) = endpoints {
                let (r_lo, r_hi) = (v_lo.min(v_hi), v_lo.max(v_hi));
                if r_lo >= min && r_hi < max {
                    fill_wrapped_masked(parts, df, wraps, in_range, active, out);
                    return;
                }
                if r_hi < min || r_lo >= max {
                    fill_wrapped_masked(parts, df, wraps, out_range, active, out);
                    return;
                }
            }
            let mut sel = [0.0f32; 64];
            match endpoints {
                // Straddling thresholds: the endpoints were already
                // point-evaluated above, so fill only the interior active
                // lanes and place the endpoint values directly instead of
                // paying for them again inside the column fill. Endpoint
                // Y positions still go through branch selection below with
                // exactly those values.
                Some((v_lo, v_hi)) => {
                    sel[active[0] as usize] = v_lo;
                    sel[*active.last().unwrap() as usize] = v_hi;
                    if active.len() > 2 {
                        fill_wrapped_masked(
                            parts,
                            df,
                            wraps,
                            input,
                            &active[1..active.len() - 1],
                            &mut sel[..out.len()],
                        );
                    }
                }
                None => {
                    fill_wrapped_masked(parts, df, wraps, input, active, &mut sel[..out.len()]);
                }
            }
            let mut in_act = [0u8; 64];
            let mut in_len = 0usize;
            let mut out_act = [0u8; 64];
            let mut out_len = 0usize;
            for &y in active {
                let v = sel[y as usize];
                if v >= min && v < max {
                    in_act[in_len] = y;
                    in_len += 1;
                } else {
                    out_act[out_len] = y;
                    out_len += 1;
                }
            }
            if in_len > 0 {
                fill_wrapped_masked(parts, df, wraps, in_range, &in_act[..in_len], out);
            }
            if out_len > 0 {
                fill_wrapped_masked(parts, df, wraps, out_range, &out_act[..out_len], out);
            }
        }
        Node::IntervalSelect {
            input,
            thresholds,
            functions,
        } => {
            let input = *input;
            // Height-range pruning: with a Y-monotone input and sorted
            // thresholds, equal endpoint branches bound every active value
            // to the same segment (segments are intervals).
            let mut endpoints = None;
            if parts.blend.is_none() && thresholds.windows(2).all(|w| w[0] <= w[1]) {
                endpoints = masked_y_endpoint_range(parts, df, wraps, input, active);
                if let Some((v_lo, v_hi)) = endpoints {
                    let branch = |v: f32| {
                        thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len())
                    };
                    let b_lo = branch(v_lo.min(v_hi));
                    if b_lo == branch(v_lo.max(v_hi)) {
                        fill_wrapped_masked(parts, df, wraps, functions[b_lo], active, out);
                        return;
                    }
                }
            }
            let mut sel = [0.0f32; 64];
            match endpoints {
                // Straddling thresholds: reuse the already-evaluated
                // endpoint values and fill only the interior lanes (see
                // the `RangeChoice` masked arm).
                Some((v_lo, v_hi)) => {
                    sel[active[0] as usize] = v_lo;
                    sel[*active.last().unwrap() as usize] = v_hi;
                    if active.len() > 2 {
                        fill_wrapped_masked(
                            parts,
                            df,
                            wraps,
                            input,
                            &active[1..active.len() - 1],
                            &mut sel[..out.len()],
                        );
                    }
                }
                None => {
                    fill_wrapped_masked(parts, df, wraps, input, active, &mut sel[..out.len()]);
                }
            }
            let n_fn = functions.len();
            if n_fn <= 16 {
                let mut branch_ids = [0u8; 64];
                let mut used_mask = 0u16;
                for &y in active {
                    let v = sel[y as usize];
                    let b = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                    branch_ids[y as usize] = b as u8;
                    used_mask |= 1u16 << b;
                }
                for (bi, &func) in functions.iter().enumerate() {
                    if (used_mask >> bi) & 1 == 0 {
                        continue;
                    }
                    let mut b_act = [0u8; 64];
                    let mut b_len = 0usize;
                    for &y in active {
                        if branch_ids[y as usize] == bi as u8 {
                            b_act[b_len] = y;
                            b_len += 1;
                        }
                    }
                    fill_wrapped_masked(parts, df, wraps, func, &b_act[..b_len], out);
                }
            } else {
                for &y in active {
                    let v = sel[y as usize];
                    let ctx = slice_for_index(parts, y as i32);
                    let b = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                    out[y as usize] = eval_wrapped(parts, df, wraps, functions[b], ctx);
                }
            }
        }
        Node::Noise {
            noise,
            xz_scale,
            y_scale,
            shift_x,
            shift_z,
        } => {
            let (noise, xz_scale, y_scale, shift_x, shift_z) =
                (*noise, *xz_scale, *y_scale, *shift_x, *shift_z);
            let shifts_yinv = shift_x.is_none_or(|s| df.is_y_invariant_node(s))
                && shift_z.is_none_or(|s| df.is_y_invariant_node(s));
            if shifts_yinv {
                let bx = parts.cell_start_block_x + parts.in_cell_x;
                let bz = parts.cell_start_block_z + parts.in_cell_z;
                let base_ctx = FunctionContext::new(bx, 0, bz);
                let sx = shift_x.map_or(0.0, |s| eval_wrapped(parts, df, wraps, s, base_ctx) as f64);
                let sz = shift_z.map_or(0.0, |s| eval_wrapped(parts, df, wraps, s, base_ctx) as f64);
                let x = bx as f64 * xz_scale + sx;
                let z = bz as f64 * xz_scale + sz;
                let (min_y, ch) = (parts.cell_noise_min_y, parts.cell_height);
                let stack = df.noise_stack(noise);
                if y_scale == 0.0 {
                    let v = stack.get(x, 0.0, z);
                    for &y in active {
                        out[y as usize] = v;
                    }
                } else if active.len() >= 4 {
                    let mut ys = [0.0f64; 64];
                    let mut tmp = [0.0f32; 64];
                    let len = active.len();
                    for k in 0..len {
                        ys[k] = ((active[k] as i32 + min_y) * ch) as f64 * y_scale;
                    }
                    stack.get_column_ys(x, z, &ys[..len], &mut tmp[..len]);
                    for k in 0..len {
                        out[active[k] as usize] = tmp[k];
                    }
                } else {
                    let col = stack.column(x, z);
                    for &y in active {
                        let yf = ((y as i32 + min_y) * ch) as f64 * y_scale;
                        out[y as usize] = stack.get_in_column(&col, yf);
                    }
                }
            } else {
                for &y in active {
                    let ctx = slice_for_index(parts, y as i32);
                    out[y as usize] = eval_unwrapped(parts, df, wraps, idx, ctx);
                }
            }
        }
        Node::OldBlendedNoise(b_idx) => {
            let b_idx = *b_idx;
            let bx = parts.cell_start_block_x + parts.in_cell_x;
            let bz = parts.cell_start_block_z + parts.in_cell_z;
            let (min_y, ch) = (parts.cell_noise_min_y, parts.cell_height);
            let (blended, fbm) = df.blended_noise(b_idx);
            let len = active.len();
            let mut ys = [0i32; 64];
            let mut tmp = [0.0f32; 64];
            for k in 0..len {
                ys[k] = (active[k] as i32 + min_y) * ch;
            }
            blended.compute_ys(fbm, bx, bz, &ys[..len], &mut tmp[..len]);
            for k in 0..len {
                out[active[k] as usize] = tmp[k];
            }
        }
        Node::Shift { kind, noise } => {
            // `Shift` varies with Y: batch it like `Noise` (`4.0 * get(x*.25,
            // y*.25, z*.25)`, the `eval_node` form). `ShiftA`/`ShiftB` are
            // Y-constant and normally taken by the entry shortcut; the arms
            // below keep the specialization when no plan is registered.
            let (kind, noise) = (*kind, *noise);
            let bx = parts.cell_start_block_x + parts.in_cell_x;
            let bz = parts.cell_start_block_z + parts.in_cell_z;
            let (min_y, ch) = (parts.cell_noise_min_y, parts.cell_height);
            let stack = df.noise_stack(noise);
            match kind {
                crate::density::ShiftKind::Shift => {
                    let len = active.len();
                    if len >= 4 {
                        let mut ys = [0.0f64; 64];
                        let mut tmp = [0.0f32; 64];
                        for k in 0..len {
                            ys[k] = ((active[k] as i32 + min_y) * ch) as f64 * 0.25;
                        }
                        stack.get_column_ys(
                            bx as f64 * 0.25,
                            bz as f64 * 0.25,
                            &ys[..len],
                            &mut tmp[..len],
                        );
                        for k in 0..len {
                            out[active[k] as usize] = 4.0 * tmp[k];
                        }
                    } else {
                        let col = stack.column(bx as f64 * 0.25, bz as f64 * 0.25);
                        for &y in active {
                            let yf = ((y as i32 + min_y) * ch) as f64 * 0.25;
                            out[y as usize] = 4.0 * stack.get_in_column(&col, yf);
                        }
                    }
                }
                crate::density::ShiftKind::ShiftA => {
                    let v = 4.0 * stack.get(bx as f64 * 0.25, 0.0, bz as f64 * 0.25);
                    for &y in active {
                        out[y as usize] = v;
                    }
                }
                crate::density::ShiftKind::ShiftB => {
                    let v = 4.0 * stack.get(bz as f64 * 0.25, bx as f64 * 0.25, 0.0);
                    for &y in active {
                        out[y as usize] = v;
                    }
                }
            }
        }
        _ => {
            for &y in active {
                let ctx = slice_for_index(parts, y as i32);
                out[y as usize] = eval_unwrapped(parts, df, wraps, idx, ctx);
            }
        }
    }
}

fn fill_identity(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    out: &mut [f32],
) {
    // Axis-aware specialization (unmasked form of the masked shortcut):
    // a Y-invariant, identity-wrapped subtree is evaluated once per column.
    if out.len() >= 2 {
        if let Some(plan) = parts.bulk_plan(df, wraps) {
            if plan.const_y[idx as usize] {
                let ctx = slice_for_index(parts, 0);
                let v = eval_wrapped(parts, df, wraps, idx, ctx);
                out.fill(v);
                return;
            }
        }
    }
    if parts.blend.is_some() && blend_fill(parts, df, wraps, idx, out) {
        return;
    }
    match df.node(idx) {
        Node::Constant(v) => {
            out.fill(*v);
        }
        Node::BlendAlpha => out.fill(1.0),
        Node::BlendOffset => out.fill(0.0),
        Node::Beardifier => match df.beardifier() {
            None => out.fill(0.0),
            Some(b) => {
                for i in 0..out.len() {
                    let ctx = slice_for_index(parts, i as i32);
                    out[i] = b.compute(ctx.x, ctx.y, ctx.z) as f32;
                }
            }
        },
        Node::Binary(crate::density::BinaryKind::Add, a, b)
        | Node::Binary(crate::density::BinaryKind::Min, a, b)
        | Node::Binary(crate::density::BinaryKind::Max, a, b) => {
            let a = *a;
            let b = *b;
            let kind = match df.node(idx) {
                Node::Binary(crate::density::BinaryKind::Add, _, _) => 0,
                Node::Binary(crate::density::BinaryKind::Min, _, _) => 1,
                _ => 2,
            };
            fill_wrapped(parts, df, wraps, a, out);
            match kind {
                0 => {
                    let mut v2 = parts.add_scratch.pop().unwrap_or_default();
                    v2.resize(out.len(), 0.0);
                    fill_wrapped(parts, df, wraps, b, &mut v2);
                    for (o, x) in out.iter_mut().zip(v2.iter()) {
                        *o += *x;
                    }
                    parts.add_scratch.push(v2);
                }
                1 => {
                    let min = df.min_value(b);
                    for i in 0..out.len() {
                        let v = out[i];
                        out[i] = if v < min {
                            v
                        } else {
                            let ctx = slice_for_index(parts, i as i32);
                            v.min(eval_wrapped(parts, df, wraps, b, ctx))
                        };
                    }
                }
                _ => {
                    let max = df.max_value(b);
                    for i in 0..out.len() {
                        let v = out[i];
                        out[i] = if v > max {
                            v
                        } else {
                            let ctx = slice_for_index(parts, i as i32);
                            v.max(eval_wrapped(parts, df, wraps, b, ctx))
                        };
                    }
                }
            }
        }
        Node::BinaryConst(crate::density::BinaryKind::Add, a, c, false) => {
            let a = *a;
            let c = *c;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o += c;
            }
        }
        Node::Binary(crate::density::BinaryKind::Mul, a, b) => {
            let a = *a;
            let b = *b;
            fill_wrapped(parts, df, wraps, a, out);
            for i in 0..out.len() {
                let v = out[i];
                out[i] = if v == 0.0 {
                    0.0
                } else {
                    let ctx = slice_for_index(parts, i as i32);
                    v * eval_wrapped(parts, df, wraps, b, ctx)
                };
            }
        }
        Node::BinaryConst(crate::density::BinaryKind::Mul, a, c, _) => {
            let a = *a;
            let c = *c;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o = if *o == 0.0 { 0.0 } else { *o * c };
            }
        }
        Node::Unary(kind, a) => {
            let kind = *kind;
            let a = *a;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o = kind.apply(*o);
            }
        }
        Node::Clamp { input, min, max } => {
            let input = *input;
            let min = *min;
            let max = *max;
            fill_wrapped(parts, df, wraps, input, out);
            for o in out.iter_mut() {
                *o = mth::clamp_f32(*o, min, max);
            }
        }
        Node::BlendDensity(inner) => {
            // 26.2 `NoiseChunk.wrapNew` (`NoiseChunk`): an empty blender replaces the
            // BlendDensity marker by its wrapped function, so there is no extra per-index forIndex
            // pass (the non-empty `BlendDensity.fillArray`, `NoiseChunk`, is not modelled).
            let inner = *inner;
            fill_wrapped(parts, df, wraps, inner, out);
        }
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => {
            let input = *input;
            let min = *min_inclusive;
            let max = *max_exclusive;
            let in_range = *when_in_range;
            let out_range = *when_out_of_range;
            // Fast path: `RangeChoice(Y-gradient, [y_min, y_max), affine(unshifted Noise), const)`
            // (Overworld noodle caves `ip1..ip4`): batch-evaluate `[lo..hi]` via `NoiseStack::get_column`
            // SoA SIMD instead of point-by-point `eval_wrapped`!
            if let Some((y_min, y_max, noise_id, xz_scale, y_scale, mul_c, add_c, out_const)) =
                match_runtime_range_noise_column(df, wraps, input, min, max, in_range, out_range)
            {
                let len = out.len();
                let (min_y_cell, cell_h) = (parts.cell_noise_min_y, parts.cell_height);
                let y_of = |i: usize| (i as i32 + min_y_cell) * cell_h;
                let lo = (0..len)
                    .position(|i| {
                        let y = y_of(i);
                        y >= y_min && y < y_max
                    })
                    .unwrap_or(len);
                let hi = (lo..len)
                    .position(|i| {
                        let y = y_of(i);
                        !(y >= y_min && y < y_max)
                    })
                    .map_or(len, |d| lo + d);
                out[..lo].fill(out_const);
                out[hi..].fill(out_const);
                for i in 0..len {
                    slice_for_index(parts, i as i32);
                }
                if lo < hi {
                    let here = parts.ctx();
                    let x = here.x as f64 * xz_scale + 0.0;
                    let z = here.z as f64 * xz_scale + 0.0;
                    let ys = |j: usize| ((lo + j) as i32 + min_y_cell) as f64 * cell_h as f64 * y_scale;
                    df.noise_stack(noise_id).get_column(x, z, ys, &mut out[lo..hi]);
                    match (mul_c, add_c) {
                        (Some(m), Some(a)) => {
                            for v in &mut out[lo..hi] {
                                let l = *v;
                                let p = if l == 0.0 { 0.0 } else { l * m };
                                *v = p + a;
                            }
                        }
                        (Some(m), None) => {
                            for v in &mut out[lo..hi] {
                                let l = *v;
                                *v = if l == 0.0 { 0.0 } else { l * m };
                            }
                        }
                        (None, Some(a)) => {
                            for v in &mut out[lo..hi] {
                                *v += a;
                            }
                        }
                        (None, None) => {}
                    }
                }
                return;
            }
            // Generalized height-range pruning (unmasked): a Y-monotone
            // input whose endpoint range lies wholly inside/outside the
            // choice interval fills one branch for the whole column; a
            // partial band is one contiguous run, filled from full-length
            // branch evaluations copied over their segments (bits are the
            // per-position fill values, exactly as a whole-column fill).
            if parts.blend.is_none() && !out.is_empty() {
                if let Some(plan) = parts.bulk_plan(df, wraps) {
                    if plan.y_mono[input as usize] != YDir::None
                        && plan.point_safe[input as usize]
                    {
                        let last = out.len() - 1;
                        let v_lo = eval_at_y_index(parts, df, wraps, input, 0);
                        let v_hi = if last == 0 {
                            v_lo
                        } else {
                            eval_at_y_index(parts, df, wraps, input, last as i32)
                        };
                        if v_lo.is_finite() && v_hi.is_finite() {
                            let (r_lo, r_hi) = (v_lo.min(v_hi), v_lo.max(v_hi));
                            if r_lo >= min && r_hi < max {
                                fill_wrapped(parts, df, wraps, in_range, out);
                                return;
                            }
                            if r_hi < min || r_lo >= max {
                                fill_wrapped(parts, df, wraps, out_range, out);
                                return;
                            }
                            fill_wrapped(parts, df, wraps, input, out);
                            let (mut lo, mut hi, mut runs) = (usize::MAX, 0usize, 0usize);
                            let mut in_run = false;
                            for i in 0..out.len() {
                                let v = out[i];
                                let inside = v >= min && v < max;
                                if inside && !in_run {
                                    runs += 1;
                                    lo = i;
                                    in_run = true;
                                } else if !inside {
                                    in_run = false;
                                }
                                if inside {
                                    hi = i + 1;
                                }
                            }
                            if runs == 0 {
                                fill_wrapped(parts, df, wraps, out_range, out);
                                return;
                            }
                            if runs == 1 {
                                let mut tmp = take_scratch(parts, out.len());
                                fill_wrapped(parts, df, wraps, in_range, &mut tmp);
                                out[lo..hi].copy_from_slice(&tmp[lo..hi]);
                                fill_wrapped(parts, df, wraps, out_range, &mut tmp);
                                out[..lo].copy_from_slice(&tmp[..lo]);
                                out[hi..].copy_from_slice(&tmp[hi..]);
                                give_back(parts, tmp);
                                return;
                            }
                            // Multiple runs cannot occur for a monotone
                            // input; keep the per-point selection (with
                            // `out` already holding the input values).
                            for i in 0..out.len() {
                                let v = out[i];
                                let ctx = slice_for_index(parts, i as i32);
                                out[i] = if v >= min && v < max {
                                    eval_wrapped(parts, df, wraps, in_range, ctx)
                                } else {
                                    eval_wrapped(parts, df, wraps, out_range, ctx)
                                };
                            }
                            return;
                        }
                    }
                }
            }
            fill_wrapped(parts, df, wraps, input, out);
            for i in 0..out.len() {
                let v = out[i];
                let ctx = slice_for_index(parts, i as i32);
                out[i] = if v >= min && v < max {
                    eval_wrapped(parts, df, wraps, in_range, ctx)
                } else {
                    eval_wrapped(parts, df, wraps, out_range, ctx)
                };
            }
        }
        Node::IntervalSelect {
            input,
            thresholds,
            functions,
        } => {
            // `IntervalSelect.fillArray` (`DensityFunctions`): fill the input, then pick
            // each point's branch from its own value and evaluate that branch at the point.
            let input = *input;
            // Height-range pruning (unmasked): equal endpoint branches for
            // a Y-monotone input bound the whole column to one segment.
            if parts.blend.is_none()
                && !out.is_empty()
                && thresholds.windows(2).all(|w| w[0] <= w[1])
            {
                if let Some(plan) = parts.bulk_plan(df, wraps) {
                    if plan.y_mono[input as usize] != YDir::None
                        && plan.point_safe[input as usize]
                    {
                        let last = out.len() - 1;
                        let v_lo = eval_at_y_index(parts, df, wraps, input, 0);
                        let v_hi = if last == 0 {
                            v_lo
                        } else {
                            eval_at_y_index(parts, df, wraps, input, last as i32)
                        };
                        if v_lo.is_finite() && v_hi.is_finite() {
                            let branch = |v: f32| {
                                thresholds
                                    .iter()
                                    .position(|t| v < *t)
                                    .unwrap_or(thresholds.len())
                            };
                            let b_lo = branch(v_lo.min(v_hi));
                            if b_lo == branch(v_lo.max(v_hi)) {
                                fill_wrapped(parts, df, wraps, functions[b_lo], out);
                                return;
                            }
                        }
                    }
                }
            }
            fill_wrapped(parts, df, wraps, input, out);
            for i in 0..out.len() {
                let v = out[i];
                let ctx = slice_for_index(parts, i as i32);
                let sel = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                out[i] = eval_wrapped(parts, df, wraps, functions[sel], ctx);
            }
        }
        Node::Cache(input) => {
            let i = *input;
            fill_wrapped(parts, df, wraps, i, out);
        }
        Node::Interpolated { input, .. } => {
            let i = *input;
            fill_wrapped(parts, df, wraps, i, out);
        }
        Node::Noise {
            noise,
            xz_scale,
            y_scale,
            shift_x: None,
            shift_z: None,
        } => {
            // `eval_node`'s `Noise` arm (`NoiseFunction.Sampler`) for every point of the fill. x and z are fixed across
            // the array, so the stack hoists their terms; the per-point y is the one `slice_for_index` sets.
            let (noise, xz_scale, y_scale) = (*noise, *xz_scale, *y_scale);
            let here = parts.ctx();
            let x = here.x as f64 * xz_scale + 0.0;
            let z = here.z as f64 * xz_scale + 0.0;
            for i in 0..out.len() {
                slice_for_index(parts, i as i32);
            }
            let (min_y, height) = (parts.cell_noise_min_y, parts.cell_height);
            if y_scale == 0.0 {
                // Y-invariant leaf: one scalar sample fills the column (the
                // masked arm's `get` form; every `get_column` lane would
                // repeat this same `y = 0` evaluation).
                let v = df.noise_stack(noise).get(x, 0.0, z);
                out.fill(v);
            } else {
                let ys = |i: usize| ((i as i32 + min_y) * height) as f64 * y_scale;
                df.noise_stack(noise).get_column(x, z, ys, out);
            }
        }
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => {
            let (axis, tiling, from_c, to_c, from_v, to_v) = (
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
            );
            if axis != Axis::Y {
                let v = crate::density::gradient_at(
                    axis,
                    tiling,
                    from_c,
                    to_c,
                    from_v,
                    to_v,
                    parts.ctx(),
                );
                out.fill(v);
            } else {
                for i in 0..out.len() {
                    let ctx = slice_for_index(parts, i as i32);
                    out[i] =
                        crate::density::gradient_at(axis, tiling, from_c, to_c, from_v, to_v, ctx);
                }
            }
        }
        Node::Shift { kind, noise } => {
            let (kind, noise) = (*kind, *noise);
            let here = parts.ctx();
            for i in 0..out.len() {
                slice_for_index(parts, i as i32);
            }
            let stack = df.noise_stack(noise);
            match kind {
                crate::density::ShiftKind::Shift => {
                    let (min_y, height) = (parts.cell_noise_min_y, parts.cell_height);
                    let ys = |i: usize| ((i as i32 + min_y) * height) as f64 * 0.25;
                    stack.get_column(here.x as f64 * 0.25, here.z as f64 * 0.25, ys, out);
                    for v in out.iter_mut() {
                        *v = 4.0 * *v;
                    }
                }
                crate::density::ShiftKind::ShiftA => {
                    let v = 4.0 * stack.get(here.x as f64 * 0.25, 0.0, here.z as f64 * 0.25);
                    out.fill(v);
                }
                crate::density::ShiftKind::ShiftB => {
                    let v = 4.0 * stack.get(here.z as f64 * 0.25, here.x as f64 * 0.25, 0.0);
                    out.fill(v);
                }
            }
        }
        Node::OldBlendedNoise(b_idx) => {
            let b_idx = *b_idx;
            let here = parts.ctx();
            for i in 0..out.len() {
                slice_for_index(parts, i as i32);
            }
            let (min_y, height) = (parts.cell_noise_min_y, parts.cell_height);
            let (blended, fbm) = df.blended_noise(b_idx);
            blended.compute_column(fbm, here.x, here.z, |i| (i as i32 + min_y) * height, out);
        }
        _ => fill_directly(parts, df, wraps, idx, out),
    }
}

/// Match `RangeChoice(Y-gradient, [min_inc, max_exc), affine(unshifted Noise), const)` at runtime
/// (mirrors `worldgen-vanilla-aot/build.rs::match_range_noise_column` with zero build-time assets).
#[allow(clippy::too_many_arguments)]
fn match_runtime_range_noise_column(
    df: &DensityFunction,
    wraps: &[WrapKind],
    input: u32,
    min_inclusive: f32,
    max_exclusive: f32,
    when_in_range: u32,
    when_out_of_range: u32,
) -> Option<(i32, i32, u32, f64, f64, Option<f32>, Option<f32>, f32)> {
    use crate::density::{Axis, TilingMode};
    if !matches!(wraps[input as usize], WrapKind::Identity)
        || !matches!(wraps[when_out_of_range as usize], WrapKind::Identity)
    {
        return None;
    }
    let Node::Gradient {
        axis: Axis::Y,
        tiling: TilingMode::ClampToEdge,
        from_coordinate,
        to_coordinate,
        from_value,
        to_value,
    } = *df.node(input)
    else {
        return None;
    };
    if from_value != from_coordinate as f32
        || to_value != to_coordinate as f32
        || min_inclusive < from_value
        || max_exclusive > to_value
    {
        return None;
    }
    let Node::Constant(out_const) = *df.node(when_out_of_range) else {
        return None;
    };
    let (mut cur, mut add_c, mut mul_c) = (when_in_range, None, None);
    if matches!(wraps[cur as usize], WrapKind::Identity) {
        if let Node::BinaryConst(BinaryKind::Add, other, c, false) = *df.node(cur) {
            add_c = Some(c);
            cur = other;
        }
    }
    if matches!(wraps[cur as usize], WrapKind::Identity) {
        if let Node::BinaryConst(BinaryKind::Mul, other, c, false) = *df.node(cur) {
            mul_c = Some(c);
            cur = other;
        }
    }
    if !matches!(wraps[cur as usize], WrapKind::Identity) {
        return None;
    }
    let Node::Noise {
        noise,
        xz_scale,
        y_scale,
        shift_x: None,
        shift_z: None,
    } = *df.node(cur)
    else {
        return None;
    };
    Some((
        min_inclusive.ceil() as i32,
        max_exclusive.ceil() as i32,
        noise,
        xz_scale,
        y_scale,
        mul_c,
        add_c,
        out_const,
    ))
}

fn interp_compute(parts: &NoiseInterp, i: usize) -> f32 {
    if !parts.interpolating {
        panic!("Trying to sample interpolator outside the interpolation loop");
    }
    let idx = if parts.filling_cell {
        (((parts.cell_height - 1 - parts.in_cell_y) * parts.cell_width + parts.in_cell_x)
            * parts.cell_width
            + parts.in_cell_z) as usize
    } else {
        parts.cell_index
    };
    parts.interpolators[i].cell_values[idx]
}

fn cache_once_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    i: usize,
    ctx: FunctionContext,
) -> f32 {
    let cache = &parts.cache_once[i];
    if cache.last_array_counter == parts.array_interpolation_counter {
        let ai = parts.array_index;
        if ai >= 0
            && (cache.cached_mask == u64::MAX || ((ai as u32) < 64 && ((cache.cached_mask >> ai) & 1) != 0))
            && let Some(&v) = cache.last_array.get(ai as usize)
        {
            return v;
        }
    }
    if parts.cache_once[i].last_counter == parts.interpolation_counter {
        return parts.cache_once[i].last_value;
    }
    parts.cache_once[i].last_counter = parts.interpolation_counter;
    let inner = parts.cache_once[i].inner;
    let v = eval_wrapped(parts, df, wraps, inner, ctx);
    parts.cache_once[i].last_value = v;
    v
}

fn cell_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    i: usize,
    ctx: FunctionContext,
) -> f32 {
    if !parts.interpolating {
        panic!("Trying to sample interpolator outside the interpolation loop");
    }
    let x = parts.in_cell_x;
    let y = parts.in_cell_y;
    let z = parts.in_cell_z;
    let w = parts.cell_width;
    let h = parts.cell_height;
    if x >= 0 && y >= 0 && z >= 0 && x < w && y < h && z < w {
        let idx = ((h - 1 - y) * w + x) * w + z;
        parts.cell_caches[i].values[idx as usize]
    } else {
        let inner = parts.cell_caches[i].inner;
        eval_wrapped(parts, df, wraps, inner, ctx)
    }
}

/// The in-cell offsets of a cell's points in `select_cell_yz`'s order: `y` descending, then `x`, then `z`.
/// Static zero-allocation tables for the standard 4×8 (Overworld/Nether) and 8×4 (End) cell shapes.
fn cell_point_order(width: i32, height: i32) -> std::borrow::Cow<'static, [[i32; 3]]> {
    fn build(width: i32, height: i32) -> Vec<[i32; 3]> {
        let mut points = Vec::with_capacity((width * width * height) as usize);
        for y in (0..height).rev() {
            for x in 0..width {
                for z in 0..width {
                    points.push([x, y, z]);
                }
            }
        }
        points
    }
    static POINTS_4X8: std::sync::LazyLock<Vec<[i32; 3]>> = std::sync::LazyLock::new(|| build(4, 8));
    static POINTS_8X4: std::sync::LazyLock<Vec<[i32; 3]>> = std::sync::LazyLock::new(|| build(8, 4));
    match (width, height) {
        (4, 8) => std::borrow::Cow::Borrowed(POINTS_4X8.as_slice()),
        (8, 4) => std::borrow::Cow::Borrowed(POINTS_8X4.as_slice()),
        _ => std::borrow::Cow::Owned(build(width, height)),
    }
}

/// Whether `select_cell_yz` may evaluate `idx` node-major over a whole cell ([`fill_cell_node`]). The subtree must be
/// pure and elementwise: constants, gradients, unblended blend markers, the beardifier, arithmetic, unary, clamp,
/// round, lerp, range-choice, interval-select, identity cache wrappers, and interpolated layers read from the cell
/// buffer. Stateful caches, active blenders, noise leaves and everything else keep the point walk.
fn cell_fillable(df: &DensityFunction, wraps: &[WrapKind], idx: u32, has_blend: bool) -> bool {
    match wraps[idx as usize] {
        WrapKind::Interpolator(_) => return true,
        WrapKind::Identity => {}
        WrapKind::CacheOnce(_) | WrapKind::UniformY(_) => return false,
    }
    match df.node(idx) {
        Node::Constant(_) | Node::Beardifier | Node::Gradient { .. } => true,
        Node::BlendAlpha | Node::BlendOffset => !has_blend,
        Node::BlendDensity(inner) => !has_blend && cell_fillable(df, wraps, *inner, has_blend),
        Node::Cache(inner) => cell_fillable(df, wraps, *inner, has_blend),
        Node::Binary(_, a, b) => {
            cell_fillable(df, wraps, *a, has_blend) && cell_fillable(df, wraps, *b, has_blend)
        }
        Node::BinaryConst(_, other, _, _) => cell_fillable(df, wraps, *other, has_blend),
        Node::Unary(_, a) => cell_fillable(df, wraps, *a, has_blend),
        Node::Clamp { input, .. } => cell_fillable(df, wraps, *input, has_blend),
        Node::Round { input, multiple, .. } => {
            cell_fillable(df, wraps, *input, has_blend) && cell_fillable(df, wraps, *multiple, has_blend)
        }
        Node::Lerp { alpha, first, second } => {
            cell_fillable(df, wraps, *alpha, has_blend)
                && cell_fillable(df, wraps, *first, has_blend)
                && cell_fillable(df, wraps, *second, has_blend)
        }
        Node::RangeChoice {
            input,
            when_in_range,
            when_out_of_range,
            ..
        } => {
            cell_fillable(df, wraps, *input, has_blend)
                && cell_fillable(df, wraps, *when_in_range, has_blend)
                && cell_fillable(df, wraps, *when_out_of_range, has_blend)
        }
        Node::IntervalSelect { input, functions, .. } => {
            cell_fillable(df, wraps, *input, has_blend)
                && functions.iter().all(|&f| cell_fillable(df, wraps, f, has_blend))
        }
        _ => false,
    }
}

/// The point walk of [`eval_wrapped`] over every point of a cell at once, node-major: `out[k]` is the value at
/// `points[k]`, with the same arithmetic per point as `eval_node` (the `Min`/`Max` bound shortcuts included). Only
/// subtrees [`cell_fillable`] accepts reach here.
fn fill_cell_node(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    points: &[[i32; 3]],
    out: &mut [f32],
) {
    if let WrapKind::Interpolator(i) = wraps[idx as usize] {
        let values = &parts.interpolators[i as usize].cell_values;
        if out.len() == values.len() {
            // `cell_point_order` visits cells in the exact flat order of `cell_values`.
            out.copy_from_slice(values);
        } else {
            let (w, h) = (parts.cell_width, parts.cell_height);
            for (o, p) in out.iter_mut().zip(points) {
                *o = values[(((h - 1 - p[1]) * w + p[0]) * w + p[2]) as usize];
            }
        }
        return;
    }
    let (sx, sy, sz) = (parts.cell_start_block_x, parts.cell_start_block_y, parts.cell_start_block_z);
    match df.node(idx) {
        Node::Constant(v) => out.fill(*v),
        Node::BlendAlpha => out.fill(1.0),
        Node::BlendOffset => out.fill(0.0),
        Node::BlendDensity(inner) | Node::Cache(inner) => {
            fill_cell_node(parts, df, wraps, *inner, points, out);
        }
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => {
            let (axis, tiling, from_c, to_c, from_v, to_v) = (
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
            );
            let ww = (parts.cell_width * parts.cell_width) as usize;
            let h = parts.cell_height as usize;
            if matches!(axis, crate::density::Axis::Y) && out.len() == ww * h {
                // `cell_point_order` groups each Y slice (`y = h-1..0`) into `w*w` contiguous elements.
                for (slice_idx, slice) in out.chunks_exact_mut(ww).enumerate() {
                    let by = sy + (h - 1 - slice_idx) as i32;
                    let v = crate::density::gradient_at(
                        axis,
                        tiling,
                        from_c,
                        to_c,
                        from_v,
                        to_v,
                        FunctionContext::new(sx, by, sz),
                    );
                    slice.fill(v);
                }
            } else {
                for (o, p) in out.iter_mut().zip(points) {
                    *o = crate::density::gradient_at(
                        axis,
                        tiling,
                        from_c,
                        to_c,
                        from_v,
                        to_v,
                        FunctionContext::new(sx + p[0], sy + p[1], sz + p[2]),
                    );
                }
            }
        }
        Node::Round { kind, input, multiple } => {
            let (kind, input, multiple) = (*kind, *input, *multiple);
            fill_cell_node(parts, df, wraps, input, points, out);
            let mut mult = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, multiple, points, &mut mult);
            for (o, &m) in out.iter_mut().zip(&mult) {
                if m != 0.0 {
                    *o = kind.round_to_integer(*o / m) * m;
                }
            }
            give_back(parts, mult);
        }
        Node::Lerp { alpha, first, second } => {
            let (alpha, first, second) = (*alpha, *first, *second);
            let mut a_buf = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, alpha, points, &mut a_buf);
            let mut all_zero = true;
            let mut all_one = true;
            for &a in &a_buf {
                all_zero &= a == 0.0;
                all_one &= a == 1.0;
            }
            if all_zero {
                give_back(parts, a_buf);
                fill_cell_node(parts, df, wraps, first, points, out);
                return;
            }
            if all_one {
                give_back(parts, a_buf);
                fill_cell_node(parts, df, wraps, second, points, out);
                return;
            }
            let mut b_buf = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, first, points, out);
            fill_cell_node(parts, df, wraps, second, points, &mut b_buf);
            for ((o, &a), &s) in out.iter_mut().zip(&a_buf).zip(&b_buf) {
                if a == 1.0 {
                    *o = s;
                } else if a != 0.0 {
                    *o = mth::lerp_f32(a, *o, s);
                }
            }
            give_back(parts, b_buf);
            give_back(parts, a_buf);
        }
        Node::IntervalSelect { input, thresholds, functions } => {
            let input = *input;
            let mut sel_in = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, input, points, &mut sel_in);
            let pick = |v: f32| thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
            let first_idx = pick(sel_in[0]);
            if sel_in[1..].iter().all(|&v| pick(v) == first_idx) {
                let target = functions[first_idx];
                give_back(parts, sel_in);
                fill_cell_node(parts, df, wraps, target, points, out);
                return;
            }
            let mut branch_buf = take_scratch(parts, out.len());
            let mut used = [false; 32];
            if functions.len() <= used.len() {
                for &v in &sel_in {
                    used[pick(v)] = true;
                }
            }
            for (bi, &func) in functions.iter().enumerate() {
                if functions.len() <= used.len() && !used[bi] {
                    continue;
                }
                fill_cell_node(parts, df, wraps, func, points, &mut branch_buf);
                for ((o, &v), &bv) in out.iter_mut().zip(&sel_in).zip(&branch_buf) {
                    if pick(v) == bi {
                        *o = bv;
                    }
                }
            }
            give_back(parts, branch_buf);
            give_back(parts, sel_in);
        }
        Node::Beardifier => match df.beardifier() {
            None => out.fill(0.0),
            Some(b)
                if !b.overlaps_box(
                    sx,
                    sy,
                    sz,
                    sx + parts.cell_width - 1,
                    sy + parts.cell_height - 1,
                    sz + parts.cell_width - 1,
                ) =>
            {
                out.fill(0.0);
            }
            Some(b) => {
                for (o, p) in out.iter_mut().zip(points) {
                    *o = b.compute(sx + p[0], sy + p[1], sz + p[2]) as f32;
                }
            }
        },
        Node::Binary(kind, a, b) => {
            let (kind, a, b) = (*kind, *a, *b);
            let (bound_min, bound_max) = (df.min_value(b), df.max_value(b));
            fill_cell_node(parts, df, wraps, a, points, out);
            match kind {
                BinaryKind::Min if out.iter().all(|&l| l <= bound_min) => return,
                BinaryKind::Max if out.iter().all(|&l| l >= bound_max) => return,
                BinaryKind::Mul | BinaryKind::Div if out.iter().all(|&l| l == 0.0) => {
                    out.fill(0.0);
                    return;
                }
                _ => {}
            }
            let mut right = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, b, points, &mut right);
            match kind {
                BinaryKind::Add => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        *o += r;
                    }
                }
                BinaryKind::Sub => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        *o -= r;
                    }
                }
                BinaryKind::Mul => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        *o = if left == 0.0 { 0.0 } else { left * r };
                    }
                }
                BinaryKind::Div => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        *o = if left == 0.0 { 0.0 } else { left / r };
                    }
                }
                BinaryKind::Min => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        // `eval_node`'s `Min` shortcut: the right operand is not used past the bound.
                        *o = if left <= bound_min { left } else { left.min(r) };
                    }
                }
                BinaryKind::Max => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        // `eval_node`'s `Max` shortcut: the right operand is not used past the bound.
                        *o = if left >= bound_max { left } else { left.max(r) };
                    }
                }
            }
            give_back(parts, right);
        }
        Node::BinaryConst(kind, other, c, value_is_left) => {
            let (kind, other, c, value_is_left) = (*kind, *other, *c, *value_is_left);
            fill_cell_node(parts, df, wraps, other, points, out);
            match (kind, value_is_left) {
                (BinaryKind::Add, true) => {
                    for o in out.iter_mut() {
                        *o = c + *o;
                    }
                }
                (BinaryKind::Add, false) => {
                    for o in out.iter_mut() {
                        *o += c;
                    }
                }
                (BinaryKind::Sub, true) => {
                    for o in out.iter_mut() {
                        *o = c - *o;
                    }
                }
                (BinaryKind::Sub, false) => {
                    for o in out.iter_mut() {
                        *o -= c;
                    }
                }
                (BinaryKind::Mul, true) => {
                    if c == 0.0 {
                        out.fill(0.0);
                    } else {
                        for o in out.iter_mut() {
                            *o = c * *o;
                        }
                    }
                }
                (BinaryKind::Mul, false) => {
                    for o in out.iter_mut() {
                        let v = *o;
                        *o = if v == 0.0 { 0.0 } else { v * c };
                    }
                }
                (BinaryKind::Div, true) => {
                    if c == 0.0 {
                        out.fill(0.0);
                    } else {
                        for o in out.iter_mut() {
                            *o = c / *o;
                        }
                    }
                }
                (BinaryKind::Div, false) => {
                    for o in out.iter_mut() {
                        let v = *o;
                        *o = if v == 0.0 { 0.0 } else { v / c };
                    }
                }
                (BinaryKind::Min, true) => {
                    for o in out.iter_mut() {
                        *o = c.min(*o);
                    }
                }
                (BinaryKind::Min, false) => {
                    for o in out.iter_mut() {
                        *o = (*o).min(c);
                    }
                }
                (BinaryKind::Max, true) => {
                    for o in out.iter_mut() {
                        *o = c.max(*o);
                    }
                }
                (BinaryKind::Max, false) => {
                    for o in out.iter_mut() {
                        *o = (*o).max(c);
                    }
                }
            }
        }
        Node::Unary(kind, a) => {
            let (kind, a) = (*kind, *a);
            fill_cell_node(parts, df, wraps, a, points, out);
            match kind {
                UnaryKind::Abs => {
                    for o in out.iter_mut() {
                        *o = o.abs();
                    }
                }
                UnaryKind::Square => {
                    for o in out.iter_mut() {
                        *o = *o * *o;
                    }
                }
                UnaryKind::Cube => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = x * x * x;
                    }
                }
                UnaryKind::Sqrt => {
                    for o in out.iter_mut() {
                        *o = o.sqrt();
                    }
                }
                UnaryKind::HalfNegative => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x } else { x * 0.5 };
                    }
                }
                UnaryKind::QuarterNegative => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x } else { x * 0.25 };
                    }
                }
                UnaryKind::Reciprocal => {
                    for o in out.iter_mut() {
                        *o = 1.0 / *o;
                    }
                }
                UnaryKind::Negate => {
                    for o in out.iter_mut() {
                        *o = -*o;
                    }
                }
                UnaryKind::Squeeze => {
                    for o in out.iter_mut() {
                        let c = o.clamp(-1.0, 1.0);
                        *o = c / 2.0 - c * c * c / 24.0;
                    }
                }
                UnaryKind::Log => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x.ln().max(0.0) } else { 0.0 };
                    }
                }
                UnaryKind::Sign => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x == 0.0 { 0.0 } else if x > 0.0 { 1.0 } else { -1.0 };
                    }
                }
            }
        }
        Node::Clamp { input, min, max } => {
            let (input, min, max) = (*input, *min, *max);
            fill_cell_node(parts, df, wraps, input, points, out);
            for o in out.iter_mut() {
                *o = mth::clamp_f32(*o, min, max);
            }
        }
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => {
            let (input, min, max) = (*input, *min_inclusive, *max_exclusive);
            let (in_range, out_range) = (*when_in_range, *when_out_of_range);
            let mut selector = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, input, points, &mut selector);
            let mut any_in = false;
            let mut all_in = true;
            for &v in &selector {
                let in_r = v >= min && v < max;
                any_in |= in_r;
                all_in &= in_r;
            }
            if all_in {
                give_back(parts, selector);
                fill_cell_node(parts, df, wraps, in_range, points, out);
                return;
            }
            if !any_in {
                give_back(parts, selector);
                fill_cell_node(parts, df, wraps, out_range, points, out);
                return;
            }
            let mut taken = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, in_range, points, &mut taken);
            fill_cell_node(parts, df, wraps, out_range, points, out);
            for ((o, &v), &t) in out.iter_mut().zip(&selector).zip(&taken) {
                if v >= min && v < max {
                    *o = t;
                }
            }
            give_back(parts, taken);
            give_back(parts, selector);
        }
        other => panic!("cell_fillable admitted {other:?}"),
    }
}

fn take_scratch(parts: &mut NoiseInterp, len: usize) -> Vec<f32> {
    let mut v = parts.add_scratch.pop().unwrap_or_default();
    v.clear();
    v.resize(len, 0.0);
    v
}

fn give_back(parts: &mut NoiseInterp, v: Vec<f32>) {
    parts.add_scratch.push(v);
}

fn alloc_slice(cell_count_y: i32, cell_count_z: i32) -> Vec<f32> {
    let size_z = (cell_count_z + 1) as usize;
    let size_y = (cell_count_y + 1) as usize;
    vec![0.0; size_z * size_y]
}

fn wrap_df(parts: &mut NoiseInterp, df: DensityFunction, fn_i: usize) -> WrappedFn {
    let n = df.node_count();
    let mut wraps = vec![WrapKind::Identity; n];
    let root = df.root();
    for i in 0..n {
        // 26.3 collapsed the cache markers into one `cache` node
        // (`CacheFunction`, `docs/26.3-upgrade-diff.md` §5) and the
        // interpolator carries its own cell sizes
        // (`InterpolatedFunction`). A `cache` node is served from
        // the per-interpolation cache, an `interpolated` node installs an
        // interpolator; there is no separate flat/2D/all-in-cell marker.
        if (i as u32 == root || df.is_cache(i as u32))
            && crate::density_sampler::y_invariant(&df, i as u32)
        {
            let id = parts.uniform_y.len() as u16;
            parts.uniform_y.push(UniformY { last: None, grid: None });
            wraps[i] = WrapKind::UniformY(id);
        } else if let Some(input) = df.cache_input(i as u32) {
            let id = parts.cache_once.len() as u16;
            parts.cache_once.push(CacheOnce {
                fn_i,
                inner: input,
                last_counter: 0,
                last_array_counter: i64::MIN,
                last_value: 0.0f32,
                last_array: Vec::new(),
                cached_mask: 0,
            });
            wraps[i] = WrapKind::CacheOnce(id);
        } else if let Some((_cell_xz, _cell_y, inner)) = df.interpolated(i as u32) {
            let id = parts.interpolators.len() as u16;
            parts.interpolators.push(NoiseInterpolator {
                fn_i,
                inner,
                slice0: alloc_slice(parts.cell_count_y, parts.cell_count_xz),
                slice1: alloc_slice(parts.cell_count_y, parts.cell_count_xz),
                noise000: 0.0,
                noise001: 0.0,
                noise100: 0.0,
                noise101: 0.0,
                noise010: 0.0,
                noise011: 0.0,
                noise110: 0.0,
                noise111: 0.0,
                cell_values: vec![0.0; (parts.cell_width * parts.cell_width * parts.cell_height) as usize],
            });
            wraps[i] = WrapKind::Interpolator(id);
        }
    }
    let plan = parts.bulk_plan_cache.get_or_build(&df, &wraps);
    let key = bulk_plan_key(&df, &wraps);
    parts.bulk_plans.push((key, plan));
    parts.bulk_plan_memo = None;
    WrappedFn { df, wraps, root }
}

/// Structurally detect a `RangeChoice(ip_toggle, min_inc..max_exc, no_interp_in, has_interp_out)`
/// in `final_w` at runtime (zero build-time assets, `FG2`): returns a `RangeGuardPlan` listing
/// all interpolators reachable ONLY inside `when_out_of_range` (never outside that `RangeChoice`
/// and never inside `ip_toggle`'s own inner expression).
fn detect_range_guard(
    final_w: &WrappedFn,
    interpolators: &[NoiseInterpolator],
    nx: usize,
    nz: usize,
    ny: usize,
) -> Option<RangeGuardPlan> {
    let df = &final_w.df;
    let wraps = &final_w.wraps;

    fn peel_cache(df: &DensityFunction, wraps: &[WrapKind], mut idx: u32) -> u32 {
        loop {
            if matches!(wraps[idx as usize], WrapKind::Interpolator(_)) {
                return idx;
            }
            match df.node(idx) {
                Node::Cache(inner) | Node::BlendDensity(inner) => idx = *inner,
                _ => return idx,
            }
        }
    }

    fn collect_ips(df: &DensityFunction, wraps: &[WrapKind], idx: u32, skip_node: Option<u32>, mask: &mut u64) {
        if skip_node == Some(idx) {
            return;
        }
        if let WrapKind::Interpolator(id) = wraps[idx as usize] {
            *mask |= 1u64 << id;
            return;
        }
        match df.node(idx) {
            Node::Constant(_)
            | Node::BlendAlpha
            | Node::BlendOffset
            | Node::Beardifier
            | Node::Gradient { .. }
            | Node::Shift { .. }
            | Node::OldBlendedNoise(_)
            | Node::EndIsland(_)
            | Node::DistanceToPoint { .. } => {}
            Node::Unary(_, a)
            | Node::BinaryConst(_, a, _, _)
            | Node::Clamp { input: a, .. }
            | Node::Slice { input: a, .. }
            | Node::BlendDensity(a)
            | Node::Cache(a)
            | Node::Interpolated { input: a, .. } => collect_ips(df, wraps, *a, skip_node, mask),
            Node::Binary(_, a, b)
            | Node::Round { input: a, multiple: b, .. }
            | Node::Pow { base: a, exponent: b } => {
                collect_ips(df, wraps, *a, skip_node, mask);
                collect_ips(df, wraps, *b, skip_node, mask);
            }
            Node::Lerp { alpha, first, second } => {
                collect_ips(df, wraps, *alpha, skip_node, mask);
                collect_ips(df, wraps, *first, skip_node, mask);
                collect_ips(df, wraps, *second, skip_node, mask);
            }
            Node::RangeChoice {
                input,
                when_in_range,
                when_out_of_range,
                ..
            } => {
                collect_ips(df, wraps, *input, skip_node, mask);
                collect_ips(df, wraps, *when_in_range, skip_node, mask);
                collect_ips(df, wraps, *when_out_of_range, skip_node, mask);
            }
            Node::IntervalSelect { input, functions, .. } => {
                collect_ips(df, wraps, *input, skip_node, mask);
                for &f in functions {
                    collect_ips(df, wraps, f, skip_node, mask);
                }
            }
            Node::Noise { shift_x, shift_z, .. } => {
                if let Some(s) = shift_x {
                    collect_ips(df, wraps, *s, skip_node, mask);
                }
                if let Some(s) = shift_z {
                    collect_ips(df, wraps, *s, skip_node, mask);
                }
            }
            Node::Spline(sp) => {
                for h in sp.headers.iter() {
                    collect_ips(df, wraps, h.coordinate, skip_node, mask);
                }
            }
            Node::FindTopSurface { density, upper_bound, .. } => {
                collect_ips(df, wraps, *density, skip_node, mask);
                collect_ips(df, wraps, *upper_bound, skip_node, mask);
            }
        }
    }

    // Search all `RangeChoice` nodes in `final_w` for one gating interpolators.
    let mut best: Option<(usize, f32, f32, u64)> = None;
    for rc_idx in 0..df.node_count() as u32 {
        let Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } = *df.node(rc_idx)
        else {
            continue;
        };
        if !(min_inclusive.is_finite() && max_exclusive.is_finite() && max_exclusive - min_inclusive > 1e-2) {
            continue;
        }
        let in_peeled = peel_cache(df, wraps, input);
        let WrapKind::Interpolator(toggle_id) = wraps[in_peeled as usize] else {
            continue;
        };
        let mut in_ips = 0u64;
        collect_ips(df, wraps, when_in_range, None, &mut in_ips);
        if in_ips != 0 {
            continue;
        }
        let mut out_ips = 0u64;
        collect_ips(df, wraps, when_out_of_range, None, &mut out_ips);
        out_ips &= !(1u64 << toggle_id);
        if out_ips == 0 {
            continue;
        }
        // Exclude any interpolator reachable outside `rc_idx` or inside `toggle_ip.inner`.
        let mut outside_ips = 0u64;
        collect_ips(df, wraps, final_w.root, Some(rc_idx), &mut outside_ips);
        collect_ips(df, wraps, interpolators[toggle_id as usize].inner, None, &mut outside_ips);
        // Also exclude any interpolator reachable inside another unguarded interpolator's inner subtree.
        for (other_i, ip) in interpolators.iter().enumerate() {
            if other_i != toggle_id as usize && ((out_ips >> other_i) & 1) == 0 {
                collect_ips(df, wraps, ip.inner, None, &mut outside_ips);
            }
        }
        let guarded = out_ips & !outside_ips;
        if guarded != 0
            && best.map_or(true, |(_, _, _, b_mask)| guarded.count_ones() > b_mask.count_ones())
        {
            best = Some((toggle_id as usize, min_inclusive, max_exclusive, guarded));
        }
    }

    let (toggle_ip, min_inc, max_exc, guarded_mask) = best?;
    Some(RangeGuardPlan {
        toggle_ip,
        min_inc,
        max_exc,
        guarded_mask,
        toggle_grid: Vec::new(),
        nx,
        nz,
        ny,
        populated: false,
    })
}

/// Zero-asset 25-corner 2D `y_inv` pre-pass (`FG5`): evaluates all batchable Y-invariant
/// `UniformY` subtrees of `final_w` across all 25 `(5 × 5)` chunk cell corners in
/// bottom-up topological order, dispatching every 2D `Noise` / `ShiftA` stack through
/// 16-wide AVX-512 / 8-wide AVX2 `NoiseStack::get_xz_batch` and every `FlatSpline`
/// directly over `[f32; 25]` tables.
fn prepass_2d_yinv_for_chunk(parts: &mut NoiseInterp, final_w: &WrappedFn) {
    use crate::density::{Axis, ShiftKind};
    let df = &final_w.df;
    let wraps = &final_w.wraps;
    let n = df.node_count();
    if n == 0 {
        return;
    }

    // 1. Mark batchable Y-invariant nodes bottom-up (every child < parent).
    let mut batchable = vec![false; n];
    for i in 0..n {
        if !df.is_y_invariant_node(i as u32) {
            continue;
        }
        batchable[i] = match df.node(i as u32) {
            Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => true,
            Node::Gradient { axis, .. } => !matches!(axis, Axis::Y),
            Node::Slice { axis: Axis::Y, input, .. } => batchable[*input as usize],
            Node::Slice { .. } => false,
            Node::Cache(a) | Node::BlendDensity(a) | Node::Unary(_, a) | Node::BinaryConst(_, a, _, _)
            | Node::Clamp { input: a, .. } => batchable[*a as usize],
            Node::Binary(_, a, b) | Node::Pow { base: a, exponent: b }
            | Node::Round { input: a, multiple: b, .. } => {
                batchable[*a as usize] && batchable[*b as usize]
            }
            Node::Lerp { alpha, first, second } => {
                batchable[*alpha as usize] && batchable[*first as usize] && batchable[*second as usize]
            }
            Node::Noise { y_scale, shift_x, shift_z, .. } => {
                *y_scale == 0.0
                    && shift_x.is_none_or(|s| batchable[s as usize])
                    && shift_z.is_none_or(|s| batchable[s as usize])
            }
            Node::Shift { kind, .. } => matches!(kind, ShiftKind::ShiftA | ShiftKind::ShiftB),
            Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                batchable[*input as usize]
                    && batchable[*when_in_range as usize]
                    && batchable[*when_out_of_range as usize]
            }
            Node::IntervalSelect { input, functions, .. } => {
                batchable[*input as usize] && functions.iter().all(|&f| batchable[f as usize])
            }
            Node::Spline(sp) => sp.headers.iter().all(|h| batchable[h.coordinate as usize]),
            _ => false,
        };
    }

    // 2. Mark only nodes reachable from batchable `UniformY` roots.
    let mut needed = vec![false; n];
    let mut any_needed = false;
    for i in (0..n).rev() {
        if matches!(wraps[i], WrapKind::UniformY(_)) && batchable[i] {
            needed[i] = true;
            any_needed = true;
        }
        if !needed[i] {
            continue;
        }
        match df.node(i as u32) {
            Node::Slice { input: a, .. }
            | Node::Cache(a)
            | Node::BlendDensity(a)
            | Node::Unary(_, a)
            | Node::BinaryConst(_, a, _, _)
            | Node::Clamp { input: a, .. } => needed[*a as usize] = true,
            Node::Binary(_, a, b)
            | Node::Pow { base: a, exponent: b }
            | Node::Round { input: a, multiple: b, .. } => {
                needed[*a as usize] = true;
                needed[*b as usize] = true;
            }
            Node::Lerp { alpha, first, second } => {
                needed[*alpha as usize] = true;
                needed[*first as usize] = true;
                needed[*second as usize] = true;
            }
            Node::Noise { shift_x, shift_z, .. } => {
                if let Some(s) = shift_x {
                    needed[*s as usize] = true;
                }
                if let Some(s) = shift_z {
                    needed[*s as usize] = true;
                }
            }
            Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                needed[*input as usize] = true;
                needed[*when_in_range as usize] = true;
                needed[*when_out_of_range as usize] = true;
            }
            Node::IntervalSelect { input, functions, .. } => {
                needed[*input as usize] = true;
                for &f in functions {
                    needed[f as usize] = true;
                }
            }
            Node::Spline(sp) => {
                for h in sp.headers.iter() {
                    needed[h.coordinate as usize] = true;
                }
            }
            _ => {}
        }
    }
    if !any_needed {
        return;
    }

    // 3. Assign compact slots and compute the 25 `(x, z)` chunk cell corners.
    let mut slot_of = vec![u16::MAX; n];
    let mut total_slots = 0usize;
    for i in 0..n {
        if needed[i] {
            slot_of[i] = total_slots as u16;
            total_slots += 1;
        }
    }
    let step = parts.cell_width;
    let ox = parts.first_cell_x * step;
    let oz = parts.first_cell_z * step;
    let mut xs_i32 = [0i32; 25];
    let mut zs_i32 = [0i32; 25];
    for gx in 0..5 {
        let bx = ox + gx as i32 * step;
        for gz in 0..5 {
            let k = gx * 5 + gz;
            xs_i32[k] = bx;
            zs_i32[k] = oz + gz as i32 * step;
        }
    }
    let mut vals = vec![[0.0f32; 25]; total_slots];
    let mut xs_f64 = [0.0f64; 25];
    let mut zs_f64 = [0.0f64; 25];

    // 4. Evaluate bottom-up in topological order.
    for i in 0..n {
        if !needed[i] {
            continue;
        }
        let dst_slot = slot_of[i] as usize;
        let mut out = [0.0f32; 25];
        match df.node(i as u32) {
            Node::Constant(c) => out = [*c; 25],
            Node::BlendAlpha => out = [1.0; 25],
            Node::BlendOffset => out = [0.0; 25],
            Node::Cache(a) | Node::BlendDensity(a) | Node::Slice { input: a, .. } => {
                out = vals[slot_of[*a as usize] as usize];
            }
            Node::Gradient {
                axis,
                tiling,
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
            } => {
                for k in 0..25 {
                    out[k] = crate::density::gradient_at(
                        *axis,
                        *tiling,
                        *from_coordinate,
                        *to_coordinate,
                        *from_value,
                        *to_value,
                        FunctionContext::new(xs_i32[k], 0, zs_i32[k]),
                    );
                }
            }
            Node::Shift { kind: ShiftKind::ShiftA, noise } => {
                for k in 0..25 {
                    xs_f64[k] = xs_i32[k] as f64 * 0.25;
                    zs_f64[k] = zs_i32[k] as f64 * 0.25;
                }
                df.noise_stack(*noise).get_xz_batch(&xs_f64, 0.0, &zs_f64, &mut out);
                for v in &mut out {
                    *v *= 4.0;
                }
            }
            Node::Shift { kind: ShiftKind::ShiftB, noise } => {
                let stack = df.noise_stack(*noise);
                for k in 0..25 {
                    out[k] = 4.0 * stack.get(zs_i32[k] as f64 * 0.25, xs_i32[k] as f64 * 0.25, 0.0);
                }
            }
            Node::Noise { noise, xz_scale, shift_x, shift_z, .. } => {
                match (shift_x, shift_z) {
                    (Some(sx), Some(sz)) => {
                        let sxa = &vals[slot_of[*sx as usize] as usize];
                        let sza = &vals[slot_of[*sz as usize] as usize];
                        for k in 0..25 {
                            xs_f64[k] = xs_i32[k] as f64 * *xz_scale + sxa[k] as f64;
                            zs_f64[k] = zs_i32[k] as f64 * *xz_scale + sza[k] as f64;
                        }
                    }
                    (Some(sx), None) => {
                        let sxa = &vals[slot_of[*sx as usize] as usize];
                        for k in 0..25 {
                            xs_f64[k] = xs_i32[k] as f64 * *xz_scale + sxa[k] as f64;
                            zs_f64[k] = zs_i32[k] as f64 * *xz_scale;
                        }
                    }
                    (None, Some(sz)) => {
                        let sza = &vals[slot_of[*sz as usize] as usize];
                        for k in 0..25 {
                            xs_f64[k] = xs_i32[k] as f64 * *xz_scale;
                            zs_f64[k] = zs_i32[k] as f64 * *xz_scale + sza[k] as f64;
                        }
                    }
                    (None, None) => {
                        for k in 0..25 {
                            xs_f64[k] = xs_i32[k] as f64 * *xz_scale;
                            zs_f64[k] = zs_i32[k] as f64 * *xz_scale;
                        }
                    }
                }
                df.noise_stack(*noise).get_xz_batch(&xs_f64, 0.0, &zs_f64, &mut out);
            }
            Node::Spline(sp) => {
                for k in 0..25 {
                    out[k] = sp.eval(&mut |coord| vals[slot_of[coord as usize] as usize][k]);
                }
            }
            Node::Unary(kind, a) => {
                let src = &vals[slot_of[*a as usize] as usize];
                for k in 0..25 {
                    out[k] = kind.apply(src[k]);
                }
            }
            Node::Binary(kind, a, b) => {
                let va = &vals[slot_of[*a as usize] as usize];
                let vb = &vals[slot_of[*b as usize] as usize];
                let min_b = df.min_value(*b);
                let max_b = df.max_value(*b);
                for k in 0..25 {
                    let l = va[k];
                    out[k] = match kind {
                        BinaryKind::Add => l + vb[k],
                        BinaryKind::Sub => l - vb[k],
                        BinaryKind::Mul => if l == 0.0 { 0.0 } else { l * vb[k] },
                        BinaryKind::Div => if l == 0.0 { 0.0 } else { l / vb[k] },
                        BinaryKind::Min => if l <= min_b { l } else { l.min(vb[k]) },
                        BinaryKind::Max => if l >= max_b { l } else { l.max(vb[k]) },
                    };
                }
            }
            Node::BinaryConst(kind, other, c, value_is_left) => {
                let v = &vals[slot_of[*other as usize] as usize];
                let c = *c;
                for k in 0..25 {
                    let (l, r) = if *value_is_left { (c, v[k]) } else { (v[k], c) };
                    out[k] = crate::density::binary(*kind, l, || r);
                }
            }
            Node::Clamp { input, min, max } => {
                let v = &vals[slot_of[*input as usize] as usize];
                for k in 0..25 {
                    out[k] = mth::clamp_f32(v[k], *min, *max);
                }
            }
            Node::Round { kind, input, multiple } => {
                let vi = &vals[slot_of[*input as usize] as usize];
                let vm = &vals[slot_of[*multiple as usize] as usize];
                for k in 0..25 {
                    let m = vm[k];
                    out[k] = if m == 0.0 { vi[k] } else { kind.round_to_integer(vi[k] / m) * m };
                }
            }
            Node::Pow { base, exponent } => {
                let vb = &vals[slot_of[*base as usize] as usize];
                let ve = &vals[slot_of[*exponent as usize] as usize];
                for k in 0..25 {
                    out[k] = (vb[k] as f64).powf(ve[k] as f64) as f32;
                }
            }
            Node::Lerp { alpha, first, second } => {
                let va = &vals[slot_of[*alpha as usize] as usize];
                let v1 = &vals[slot_of[*first as usize] as usize];
                let v2 = &vals[slot_of[*second as usize] as usize];
                for k in 0..25 {
                    let a = va[k];
                    out[k] = if a == 0.0 {
                        v1[k]
                    } else if a == 1.0 {
                        v2[k]
                    } else {
                        mth::lerp_f32(a, v1[k], v2[k])
                    };
                }
            }
            Node::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let vs = &vals[slot_of[*input as usize] as usize];
                let vi = &vals[slot_of[*when_in_range as usize] as usize];
                let vo = &vals[slot_of[*when_out_of_range as usize] as usize];
                for k in 0..25 {
                    let s = vs[k];
                    out[k] = if s >= *min_inclusive && s < *max_exclusive { vi[k] } else { vo[k] };
                }
            }
            Node::IntervalSelect { input, thresholds, functions } => {
                let vs = &vals[slot_of[*input as usize] as usize];
                for k in 0..25 {
                    let s = vs[k];
                    let sel = thresholds.iter().position(|t| s < *t).unwrap_or(thresholds.len());
                    out[k] = vals[slot_of[functions[sel] as usize] as usize][k];
                }
            }
            Node::EndIsland(_) => {
                for k in 0..25 {
                    out[k] = df.eval_node(
                        i as u32,
                        FunctionContext::new(xs_i32[k], 0, zs_i32[k]),
                        &mut |_, _| unreachable!(),
                    );
                }
            }
            _ => unreachable!("non-batchable node marked needed"),
        }
        vals[dst_slot] = out;
        if let WrapKind::UniformY(u_slot) = wraps[i] {
            parts.uniform_y[u_slot as usize].grid = Some((out, ox, oz, step));
        }
    }
}

impl NoiseChunk {
    /// `NoiseChunk` constructor (`NoiseChunk`) for a chunk: the
    /// origin is `(chunkX << 4, chunkZ << 4)` and the x/z cell count is
    /// `16 / cellWidth`.
    ///
    /// `beardifier` is `NoiseBasedChunkGenerator.createNoiseChunk`'s
    /// `Beardifier.forStructuresInChunk(structureManager, chunk.getPos())`
    /// (`NoiseBasedChunkGenerator`); `None` is the marker-only
    /// case (probes, column queries), which evaluates to 0.
    pub fn new(
        rs: &RandomState,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        Self::new_with_origin(
            rs,
            SampleVolume::chunk(chunk_x, chunk_z, min_y, height),
            16 / cell_width,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
        )
    }

    /// `NoiseChunk` over the block box `volume` with an explicit x/z cell count
    /// (`NoiseChunk`). Chunk generation passes
    /// [`SampleVolume::chunk`]; base-height and base-column queries pass
    /// [`SampleVolume::column`], the `1 x height x 1` volume of
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn`
    /// (`NoiseBasedChunkGenerator`). The aquifer window and its
    /// preliminary-surface scan come from `volume`, so a query's result does not
    /// depend on which columns were sampled before it.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_origin(
        rs: &RandomState,
        volume: SampleVolume,
        cell_count_xz: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        Self::new_with_origin_blended(
            rs,
            volume,
            cell_count_xz,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
            None,
        )
    }

    /// [`NoiseChunk::new`] of a chunk with its blender (`NoiseBasedChunkGenerator.createNoiseChunk`,
    /// NoiseBasedChunkGenerator). `None` is the unblended chunk.
    #[allow(clippy::too_many_arguments)]
    pub fn new_blended(
        rs: &RandomState,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
        blender: Option<Blender>,
    ) -> Self {
        Self::new_with_origin_blended(
            rs,
            SampleVolume::chunk(chunk_x, chunk_z, min_y, height),
            16 / cell_width,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
            blender,
        )
    }

    /// [`NoiseChunk::new_with_origin`] with the chunk's blender. The blend is part of the chunk from its first
    /// query: the aquifer's preliminary surface level, computed below, goes through it (NoiseChunk).
    /// A blended chunk keeps its own preliminary cache; the shared one holds unblended values of other chunks.
    #[allow(clippy::too_many_arguments)]
    fn new_with_origin_blended(
        rs: &RandomState,
        volume: SampleVolume,
        cell_count_xz: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
        blender: Option<Blender>,
    ) -> Self {
        let (min_block_x, min_block_z, min_y) = (volume.min_x, volume.min_z, volume.min_y);
        let height = volume.height();
        let cell_count_y = mth::floor_div(height, cell_height);
        let cell_noise_min_y = mth::floor_div(min_y, cell_height);
        let first_cell_x = mth::floor_div(min_block_x, cell_width);
        let first_cell_z = mth::floor_div(min_block_z, cell_width);
        let mut interp = NoiseInterp {
            blend: None,
            interpolators: Vec::new(),
            cell_caches: Vec::new(),
            cache_once: Vec::new(),
            uniform_y: Vec::new(),
            add_scratch: Vec::new(),
            interpolating: false,
            filling_cell: false,
            cell_start_block_x: 0,
            cell_start_block_y: 0,
            cell_start_block_z: 0,
            in_cell_x: 0,
            in_cell_y: 0,
            in_cell_z: 0,
            cell_index: 0,
            interpolation_counter: 0,
            array_interpolation_counter: 0,
            array_index: 0,
            cell_width,
            cell_height,
            cell_count_xz,
            cell_count_y,
            cell_noise_min_y,
            first_cell_x,
            first_cell_z,
            prelim_window: PrelimLocalPages::new(),
            bulk_plans: Vec::new(),
            bulk_plan_memo: None,
            bulk_plan_cache: rs.bulk_plan_cache.clone(),
            cell_points: cell_point_order(cell_width, cell_height),
            col_cache_xz: (i32::MIN, i32::MIN),
            col_noises: Vec::with_capacity(8),
            col_blended: Vec::with_capacity(2),
        };

        let mut fns = Vec::new();
        let wrap_aquifer = |interp: &mut NoiseInterp, fns: &mut Vec<WrappedFn>, name: &str| -> (usize, u32) {
            let df = rs
                .aquifer_field(name)
                .unwrap_or_else(|| panic!("settings without an aquifers function {name}"))
                .clone();
            let fn_i = fns.len();
            let w = wrap_df(interp, df, fn_i);
            let root = w.root;
            fns.push(w);
            (fn_i, root)
        };

        // 26.3: `chunk_surface_level` replaced `preliminary_surface_level` in
        // the router (`NoiseRouter`) and the aquifer channels are the
        // `aquifers` sub-tree (`Aquifer`). Keeping `prelim_df` out
        // of `fns`/interpolators avoids registering unused `NoiseInterpolator`s.
        let prelim_df = rs.router_field("chunk_surface_level").clone();
        // `NoiseGeneratorSettings.aquifers` is `Optional`
        // (`NoiseGeneratorSettings`): the nether and end settings carry
        // no `aquifers` key at all, and vanilla then builds no
        // `NoiseBasedAquifer` (`NoiseChunk`), so their channels are never
        // sampled and the four `aquifers/*` documents need not exist.
        let (barrier, floodedness, spread, lava) = if aquifers {
            (
                Some(wrap_aquifer(&mut interp, &mut fns, "barrier")),
                Some(wrap_aquifer(&mut interp, &mut fns, "fluid_level_floodedness")),
                Some(wrap_aquifer(&mut interp, &mut fns, "fluid_level_spread")),
                Some(wrap_aquifer(&mut interp, &mut fns, "lava")),
            )
        } else {
            (None, None, None, None)
        };
        // `aquifers.exclusion` is sampled at points (`Aquifer.computeSurfaceLevel`), so it is
        // kept as the compiled function rather than wrapped in the cell caches.
        let exclusion = aquifers.then(|| {
            rs.aquifer_field("exclusion")
                .unwrap_or_else(|| panic!("settings without an aquifers function exclusion"))
                .clone()
        });
        let (blend, prelim_cache) = match blender.filter(|b| !b.is_empty()) {
            Some(blender) => {
                let output = blender.blend_offset_and_factor_volume(volume.min_x, volume.max_x, volume.min_z, volume.max_z);
                (
                    Some(Box::new(BlendState { blender, output })),
                    std::sync::Arc::new(PrelimCache::new()),
                )
            }
            None => (None, rs.prelim_cache.clone()),
        };
        let has_blend = blend.is_some();
        // The full-noise density (`NoiseChunk`) is `cacheAllInCell(finalDensity)`. The router's
        // `final_density` already contains the `minecraft:beardifier` term (see `RandomState::final_density`); the
        // chunk's `beardifier` source is set here (0 when absent). The wrap below becomes the `CacheAllInCell`.
        let final_df = rs.final_density().clone().with_beardifier(beardifier);
        let final_fn = fns.len();
        let final_w = wrap_df(&mut interp, final_df, final_fn);
        let final_fillable = cell_fillable(&final_w.df, &final_w.wraps, final_w.root, has_blend);
        let final_d = (final_fn, final_w.root);
        fns.push(final_w);

        // Synthetic CacheAllInCell around wrapped final_density (`NoiseChunk`).
        let full_cache = interp.cell_caches.len();
        let len = (cell_width * cell_width * cell_height) as usize;
        interp.cell_caches.push(CacheAllInCell {
            fn_i: final_d.0,
            inner: final_d.1,
            values: vec![0.0f32; len],
            fillable: final_fillable,
        });
        interp.blend = blend;
        #[cfg(feature = "vanilla-aot")]
        let aot_overworld = if interp.blend.is_none()
            && cell_width == 4
            && cell_height == 8
            && interp.interpolators.len() == 5
        {
            rs.overworld_aot_noises()
        } else {
            None
        };
        #[cfg(feature = "vanilla-aot")]
        let aot_nether = if interp.blend.is_none()
            && cell_width == 4
            && cell_height == 8
            && interp.interpolators.len() == 1
        {
            rs.nether_aot_noises()
        } else {
            None
        };

        let (direct_aquifer_noises, barrier_max_abs, channels_pure) = if aquifers {
            let channels = [
                barrier.unwrap(),
                floodedness.unwrap(),
                spread.unwrap(),
                lava.unwrap(),
            ];
            let mut direct = [None; 4];
            let mut pure = true;
            for (ci, &(fn_i, root)) in channels.iter().enumerate() {
                let w = &fns[fn_i];
                let ch_pure = w
                    .wraps
                    .iter()
                    .all(|wk| matches!(wk, WrapKind::Identity | WrapKind::UniformY(_)));
                pure &= ch_pure;
                if matches!(
                    w.wraps[root as usize],
                    WrapKind::Identity | WrapKind::UniformY(_)
                ) {
                    if let Some((noise_idx, xz_scale, y_scale)) = w.df.pure_unshifted_noise(root) {
                        direct[ci] = Some((fn_i, noise_idx, xz_scale, y_scale));
                    }
                }
            }
            let b_max = direct[0].and_then(|(fn_i, noise_idx, _, _)| {
                fns[fn_i]
                    .df
                    .noise_stack(noise_idx)
                    .tight_perlin_abs_bound()
                    .map(f64::from)
            });
            (direct, b_max, pure)
        } else {
            ([None; 4], None, false)
        };

        let range_guard = if !has_blend
            && interp.cell_caches.len() == 1
            && interp.interpolators.len() >= 2
            && interp.interpolators.len() <= 64
            && (cell_count_y + 1) <= 64
            && interp.interpolators.iter().all(|ip| ip.fn_i == final_fn)
        {
            detect_range_guard(
                &fns[final_fn],
                &interp.interpolators,
                (cell_count_xz + 1) as usize,
                (cell_count_xz + 1) as usize,
                (cell_count_y + 1) as usize,
            )
        } else {
            None
        };

        let mut this = Self {
            interp,
            fns,
            prelim_df,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld,
            #[cfg(feature = "vanilla-aot")]
            aot_chunk_slices: None,
            #[cfg(feature = "vanilla-aot")]
            aot_nether,
            aot_cell_uniform: None,
            sky_prune_above_y: i32::MAX,
            final_field: final_d,
            direct_aquifer_noises,
            default_block,
            aquifer: Aquifer::Disabled(picker),
            full_cache,
            prelim_cache,
            range_guard,
            yinv_prepassed: false,
            volume,
            surface_levels: None,
            last_density: 0.0,
        };

        if aquifers {
            let grid = volume.aquifer_grid();
            let [min_x, min_z, max_x, max_z] = grid.surface_scan_bounds();
            let max_prelim = this.max_preliminary_surface_level(min_x, min_z, max_x, max_z);
            let shared_aquifer = if has_blend { None } else { rs.aquifer_cache.clone() };
            this.aquifer = Aquifer::Noise(
                NoiseBasedAquifer::new(
                    volume,
                    rs.aquifer_random,
                    picker,
                    barrier.unwrap(),
                    floodedness.unwrap(),
                    spread.unwrap(),
                    lava.unwrap(),
                    exclusion.unwrap(),
                    max_prelim,
                    barrier_max_abs,
                    channels_pure,
                )
                .with_shared_cache(shared_aquifer),
            );
        }

        this
    }

    /// The blender of this chunk (`NoiseChunk`): a non-empty blender is sampled through its
    /// alpha/offset buffer over the chunk volume, and `BlendDensity` blends the final density. An empty
    /// blender leaves the chunk unblended.
    /// `Blender.getCarvingFilter()` of this chunk's blender: `None` for an unblended chunk, or a blender
    /// with no old neighbour (`NoiseBasedChunkGenerator.generateCarvers` passes it to `applyCarvingMask`).
    pub fn carving_filter(&self) -> Option<CarvingFilter> {
        self.interp.blend.as_deref().and_then(|b| b.blender.carving_filter().cloned())
    }

    pub fn cell_width(&self) -> i32 {
        self.interp.cell_width
    }
    pub fn cell_height(&self) -> i32 {
        self.interp.cell_height
    }
    pub fn cell_count_y(&self) -> i32 {
        self.interp.cell_count_y
    }
    pub fn cell_noise_min_y(&self) -> i32 {
        self.interp.cell_noise_min_y
    }
    pub fn should_schedule_fluid_update(&self) -> bool {
        self.aquifer.should_schedule_fluid_update()
    }
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn`
    /// (`NoiseBasedChunkGenerator`): sample `final_density`
    /// directly at every block Y of one column (top down through a
    /// `1 x height x 1` volume), ask the aquifer for the substance and return
    /// `blockY + 1` for the first state the tester accepts.
    ///
    /// This is NOT the cell-interpolation path `get_interpolated_state` walks:
    /// vanilla's single-column queries take a height-1-wide volume, so the
    /// interpolator sees its `sizeXZ == 1` fast path and every block is a
    /// direct sample.
    /// [`Self::first_occupied_height`] plus the column it walked, for
    /// `ChunkGenerator.getBaseColumn`.
    pub fn base_column(
        &mut self,
        block_x: i32,
        block_z: i32,
        min_y: i32,
        height: i32,
        tester: &dyn Fn(BlockState) -> bool,
        needs_full_column: bool,
    ) -> (Option<i32>, Vec<BlockState>) {
        let mut column = vec![BlockState::AIR; height.max(0) as usize];
        if height <= 0 {
            return (None, column);
        }
        let (fn_i, root) = self.final_field;
        // One evaluation per cell corner, then a trilinear fill: this is
        // `InterpolatedFunction.Sampler.sampleVolume`'s block-step fast path
        // (`InterpolatedFunction`), which is what keeps vanilla's
        // `getBaseHeight` cheap.
        let ys: Vec<i32> = (min_y..min_y + height).collect();
        let samples = self.fns[fn_i]
            .df
            .sample_cell_column(self.fns[fn_i].df.layer_of(root), &[block_x], &ys, &[block_z]);
        let mut found = None;
        for (i, y) in ys.iter().enumerate().rev() {
            let ctx = FunctionContext::new(block_x, *y, block_z);
            let state = match self.aquifer_substance(ctx, samples[i]) {
                Some(base) => base,
                None => self.default_block,
            };
            column[(y - min_y) as usize] = state;
            if found.is_none() && tester(state) {
                found = Some(y + 1);
                // `iterateNoiseColumn` returns at the first hit; the rest of
                // the column is not needed for a height query.
                if !needs_full_column {
                    break;
                }
            }
        }
        (found, column)
    }

    pub fn first_occupied_height(
        &mut self,
        block_x: i32,
        block_z: i32,
        min_y: i32,
        height: i32,
        tester: &dyn Fn(BlockState) -> bool,
    ) -> Option<i32> {
        // `iterateNoiseColumn` returns at the first hit, so the column buffer
        // is filled only as far as the tester accepts.
        self.base_column(block_x, block_z, min_y, height, tester, false).0
    }

    /// `Aquifer.NoiseBasedAquifer.computeSubstance`
    /// (`Aquifer`):
    /// query the chunk's existing aquifer without moving its state per block.
    pub fn aquifer_substance(&mut self, ctx: FunctionContext, density: f32) -> Option<BlockState> {
        match &mut self.aquifer {
            Aquifer::Disabled(p) => crate::aquifer::disabled_substance(density as f64, ctx, *p),
            Aquifer::Noise(a) => {
                let mut host = AquiferHost {
                    interp: &mut self.interp,
                    fns: &self.fns,
                    barrier: a.barrier_fn,
                    flood: a.floodedness_fn,
                    spread: a.spread_fn,
                    lava: a.lava_fn,
                    direct: self.direct_aquifer_noises,
                    prelim_df: &self.prelim_df,
                    #[cfg(feature = "vanilla-aot")]
                    aot_overworld: self.aot_overworld.as_deref(),
                    prelim_cache: &self.prelim_cache,
                };
                a.compute_substance_generic(ctx, density as f64, &mut host)
            }
        }
    }


    /// `NoiseChunk.maxPreliminarySurfaceLevel` (`NoiseChunk`).
    pub fn max_preliminary_surface_level(
        &mut self,
        min_block_x: i32,
        min_block_z: i32,
        max_block_x: i32,
        max_block_z: i32,
    ) -> i32 {
        let mut max_y = i32::MIN;
        let mut z = min_block_z;
        while z <= max_block_z {
            let mut x = min_block_x;
            while x <= max_block_x {
                max_y = max_y.max(self.preliminary_surface_level(x, z));
                x += 4;
            }
            z += 4;
        }
        max_y
    }

    /// `NoiseChunk.preliminarySurfaceLevel` (`NoiseChunk`).
    pub fn preliminary_surface_level(&mut self, sample_x: i32, sample_z: i32) -> i32 {
        let qx = (sample_x >> 2) << 2;
        let qz = (sample_z >> 2) << 2;
        prelim_cached(
            &mut self.interp,
            &self.prelim_cache,
            &self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            self.aot_overworld.as_deref(),
            qx,
            qz,
        )
    }

    /// `MaterialRuleContext.getMinSurfaceLevel`'s sample of `chunk_surface_level`
    /// (`MaterialRuleContext`). A block inside `volume` reads the buffer
    /// vanilla fills by `sampleVolume` over the same columns (`MaterialRuleContext`,
    /// `InterpolatedFunction`). A block outside takes the point `sampleValue`
    /// (`MaterialRuleContext`).
    pub fn chunk_surface_level(&mut self, block_x: i32, block_z: i32) -> f32 {
        let v = self.volume;
        if block_x < v.min_x || block_x > v.max_x || block_z < v.min_z || block_z > v.max_z {
            let view = self.interp.blend.as_deref().map(BlendView);
            let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
            return self.prelim_df.compute_with(FunctionContext::new(block_x, 0, block_z), blend);
        }
        if self.surface_levels.is_none() {
            if self.interp.blend.is_none()
                && (v.min_x & 15) == 0
                && (v.min_z & 15) == 0
                && v.max_x == v.min_x + 15
                && v.max_z == v.min_z + 15
                && matches!(self.prelim_df.interpolated(self.prelim_df.root()), Some((16, 1, _)))
            {
                // Fast 4-corner bilinear fill for unblended 16×1 `chunk_surface_level`:
                // evaluates only the 4 chunk corners through `prelim_cached`/AOT (shared across
                // 4 adjacent chunks) instead of running `sample_cell_column_with` from scratch.
                let x0 = v.min_x;
                let z0 = v.min_z;
                let exact_int_prelim = self.prelim_df.is_find_top_surface_inner();
                let c00 = if exact_int_prelim {
                    self.preliminary_surface_level(x0, z0) as f32
                } else {
                    self.prelim_df.compute_volume_with(FunctionContext::new(x0, 0, z0), None)
                };
                let c10 = if exact_int_prelim {
                    self.preliminary_surface_level(x0 + 16, z0) as f32
                } else {
                    self.prelim_df.compute_volume_with(FunctionContext::new(x0 + 16, 0, z0), None)
                };
                let c01 = if exact_int_prelim {
                    self.preliminary_surface_level(x0, z0 + 16) as f32
                } else {
                    self.prelim_df.compute_volume_with(FunctionContext::new(x0, 0, z0 + 16), None)
                };
                let c11 = if exact_int_prelim {
                    self.preliminary_surface_level(x0 + 16, z0 + 16) as f32
                } else {
                    self.prelim_df.compute_volume_with(FunctionContext::new(x0 + 16, 0, z0 + 16), None)
                };
                let mut out = vec![0.0f32; 256];
                for z in 0..16usize {
                    let az = z as f32 * (1.0f32 / 16.0f32);
                    let v0_ = mth::lerp_f32(az, c00, c01);
                    let v1_ = mth::lerp_f32(az, c10, c11);
                    let row = z * 16;
                    for x in 0..16usize {
                        let ax = x as f32 * (1.0f32 / 16.0f32);
                        out[row + x] = mth::lerp_f32(ax, v0_, v1_);
                    }
                }
                self.surface_levels = Some(out);
            } else {
                let view = self.interp.blend.as_deref().map(BlendView);
                let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
                let df = &self.prelim_df;
                let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
                let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
                self.surface_levels =
                    Some(df.sample_cell_column_with(df.layer_of(df.root()), &xs, &[0], &zs, blend));
            }
        }
        let width = (v.max_x - v.min_x + 1) as usize;
        let index = (block_z - v.min_z) as usize * width + (block_x - v.min_x) as usize;
        self.surface_levels.as_ref().expect("filled above")[index]
    }

    fn eval_fn(&mut self, fn_i: usize, idx: u32, ctx: FunctionContext) -> f32 {
        eval_fn_parts(&mut self.interp, &self.fns, fn_i, idx, ctx)
    }

    #[inline]
    fn air_cutoff_y(&self) -> i32 {
        match &self.aquifer {
            Aquifer::Noise(a) => a.skip_sampling_above_y().max(a.global.sea_level - 1),
            Aquifer::Disabled(fp) => fp.sea_level - 1,
        }
    }

    /// `NoiseChunk.initializeForFirstCellX` (`NoiseChunk`).
    pub fn initialize_for_first_cell_x(&mut self) {
        self.initialize_for_first_cell_x_inner(i32::MAX);
    }

    /// Like [`Self::initialize_for_first_cell_x`] for `fill_blocks_into`: enables
    /// exact all-air sky pruning above `air_cutoff_y` when no beardifier is present.
    pub(crate) fn initialize_for_first_cell_x_for_fill(&mut self) {
        let cutoff = self.air_cutoff_y();
        self.initialize_for_first_cell_x_inner(cutoff);
    }

    fn initialize_for_first_cell_x_inner(&mut self, sky_prune_above_y: i32) {
        if self.interp.interpolating {
            panic!("Starting interpolation twice");
        }
        self.interp.interpolating = true;
        self.interp.interpolation_counter = 0;
        self.aot_cell_uniform = None;
        self.sky_prune_above_y = sky_prune_above_y;
        #[cfg(feature = "vanilla-aot")]
        let aot_active = self.aot_overworld.is_some() || self.aot_nether.is_some();
        #[cfg(not(feature = "vanilla-aot"))]
        let aot_active = false;
        #[cfg(feature = "vanilla-aot")]
        if sky_prune_above_y < i32::MAX
            && let Some(aot) = self.aot_overworld.as_deref()
        {
            let ny = (self.interp.cell_count_y + 1) as usize;
            if self.interp.cell_count_xz == 4 && self.interp.cell_width == 4 && ny <= 64 {
                let bx0 = self.interp.first_cell_x * self.interp.cell_width;
                let bz0 = self.interp.first_cell_z * self.interp.cell_width;
                let y_start = self.interp.cell_noise_min_y * self.interp.cell_height;
                let y_step = self.interp.cell_height;
                let total = 25 * ny;
                let fn_i = self.final_field.0;
                let has_beardifier = self.fns[fn_i].df.beardifier().is_some_and(|b| {
                    b.overlaps_box(
                        bx0,
                        y_start,
                        bz0,
                        bx0 + 15,
                        y_start + self.interp.cell_count_y * y_step - 1,
                        bz0 + 15,
                    )
                });
                let mut slices = AOT_CHUNK_SLICES_TLS.with(|slot| slot.borrow_mut().take()).unwrap_or_else(|| {
                    Box::new(AotOverworldChunkSlices {
                        ny,
                        s0: vec![0.0f32; total],
                        s1: vec![0.0f32; total],
                        s2: vec![0.0f32; total],
                        s3: vec![0.0f32; total],
                        s4: vec![0.0f32; total],
                    })
                });
                slices.ny = ny;
                if slices.s0.len() < total {
                    slices.s0.resize(total, 0.0f32);
                    slices.s1.resize(total, 0.0f32);
                    slices.s2.resize(total, 0.0f32);
                    slices.s3.resize(total, 0.0f32);
                    slices.s4.resize(total, 0.0f32);
                }
                fill_overworld_chunk_slices_dispatch(
                    aot,
                    bx0,
                    bz0,
                    y_start,
                    y_step,
                    ny,
                    sky_prune_above_y,
                    has_beardifier,
                    &mut slices.s0[..total],
                    &mut slices.s1[..total],
                    &mut slices.s2[..total],
                    &mut slices.s3[..total],
                    &mut slices.s4[..total],
                );
                self.aot_chunk_slices = Some(slices);
            }
        }
        // `FG5`: batch-evaluate all 25 `(cx, cz)` chunk corners of every batchable 2D
        // `UniformY` node in `final_fn` via 16-wide AVX-512 `get_xz_batch` + `FlatSpline`.
        // Skipped when AOT is active because `fill_slice` dispatches directly to the
        // compiled AOT kernel and never consults `interp`'s 2D prepass or `rg.toggle_grid`.
        if !aot_active && !self.yinv_prepassed && self.interp.blend.is_none() && self.interp.cell_count_xz == 4 {
            let final_fn = self.final_field.0;
            prepass_2d_yinv_for_chunk(&mut self.interp, &self.fns[final_fn]);
            self.yinv_prepassed = true;
        }
        // `FG2`: pre-evaluate the gating toggle interpolator (e.g. Overworld `noodle_toggle`)
        // across all `nx × nz × ny` corners so `fill_slice` can prune ~75% of dead noodle corners.
        // Skipped when AOT is active: `fill_slice` populates `ip.slice0`/`slice1` via AOT directly,
        // which `select_cell_yz` reads without touching `rg.toggle_grid`.
        if !aot_active
            && let Some(mut rg) = self.range_guard.take()
        {
            if !rg.populated {
                let needed = rg.nx * rg.nz * rg.ny;
                if rg.toggle_grid.len() < needed {
                    rg.toggle_grid.resize(needed, 0.0f32);
                }
                let ip = &self.interp.interpolators[rg.toggle_ip];
                let (fn_i, inner) = (ip.fn_i, ip.inner);
                let stride = rg.ny;
                let x_stride = rg.nz * stride;
                for x_idx in 0..rg.nx {
                    let cell_x = self.interp.first_cell_x + x_idx as i32;
                    self.interp.cell_start_block_x = cell_x * self.interp.cell_width;
                    self.interp.in_cell_x = 0;
                    for z_idx in 0..rg.nz {
                        let cell_z = self.interp.first_cell_z + z_idx as i32;
                        self.interp.cell_start_block_z = cell_z * self.interp.cell_width;
                        self.interp.in_cell_z = 0;
                        self.interp.array_interpolation_counter += 1;
                        let off = x_idx * x_stride + z_idx * stride;
                        fill_wrapped(
                            &mut self.interp,
                            &self.fns[fn_i].df,
                            &self.fns[fn_i].wraps,
                            inner,
                            &mut rg.toggle_grid[off..off + stride],
                        );
                    }
                }
                rg.populated = true;
            }
            self.range_guard = Some(rg);
        }
        self.fill_slice(true, self.interp.first_cell_x);
    }

    /// `NoiseChunk.advanceCellX` (`NoiseChunk`).
    pub fn advance_cell_x(&mut self, cell_x_index: i32) {
        self.fill_slice(false, self.interp.first_cell_x + cell_x_index + 1);
        self.interp.cell_start_block_x =
            (self.interp.first_cell_x + cell_x_index) * self.interp.cell_width;
    }

    fn fill_slice(&mut self, slice0: bool, cell_x: i32) {
        self.interp.cell_start_block_x = cell_x * self.interp.cell_width;
        self.interp.in_cell_x = 0;
        let stride = (self.interp.cell_count_y + 1) as usize;
        #[cfg(feature = "vanilla-aot")]
        if let Some(slices) = self.aot_chunk_slices.as_deref() {
            let gx = (cell_x - self.interp.first_cell_x) as usize;
            let slice_len = 5 * slices.ny;
            let off = gx * slice_len;
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let (d0, d1, d2, d3, d4) = if slice0 {
                (&mut ip0.slice0, &mut ip1.slice0, &mut ip2.slice0, &mut ip3.slice0, &mut ip4.slice0)
            } else {
                (&mut ip0.slice1, &mut ip1.slice1, &mut ip2.slice1, &mut ip3.slice1, &mut ip4.slice1)
            };
            d0[..slice_len].copy_from_slice(&slices.s0[off..off + slice_len]);
            d1[..slice_len].copy_from_slice(&slices.s1[off..off + slice_len]);
            d2[..slice_len].copy_from_slice(&slices.s2[off..off + slice_len]);
            d3[..slice_len].copy_from_slice(&slices.s3[off..off + slice_len]);
            d4[..slice_len].copy_from_slice(&slices.s4[off..off + slice_len]);
            self.interp.array_interpolation_counter += (self.interp.cell_count_xz as i64) + 2;
            return;
        }
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = self.aot_overworld.as_deref() {
            let block_x = self.interp.cell_start_block_x;
            let y_start = self.interp.cell_noise_min_y * self.interp.cell_height;
            let y_step = self.interp.cell_height;
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let (s0, s1, s2, s3, s4) = if slice0 {
                (&mut ip0.slice0, &mut ip1.slice0, &mut ip2.slice0, &mut ip3.slice0, &mut ip4.slice0)
            } else {
                (&mut ip0.slice1, &mut ip1.slice1, &mut ip2.slice1, &mut ip3.slice1, &mut ip4.slice1)
            };
            for cell_z_index in 0..=self.interp.cell_count_xz {
                let cell_z = self.interp.first_cell_z + cell_z_index;
                let block_z = cell_z * self.interp.cell_width;
                self.interp.cell_start_block_z = block_z;
                self.interp.in_cell_z = 0;
                self.interp.array_interpolation_counter += 1;
                let start = cell_z_index as usize * stride;
                fill_overworld_final_slice_dispatch(
                    aot,
                    block_x,
                    block_z,
                    y_start,
                    y_step,
                    &mut s0[start..start + stride],
                    &mut s1[start..start + stride],
                    &mut s2[start..start + stride],
                    &mut s3[start..start + stride],
                    &mut s4[start..start + stride],
                );
            }
            self.interp.array_interpolation_counter += 1;
            return;
        }
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = self.aot_nether.as_deref() {
            let block_x = self.interp.cell_start_block_x;
            let y_start = self.interp.cell_noise_min_y * self.interp.cell_height;
            let y_step = self.interp.cell_height;
            let [ip0] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla nether always has 1 interpolator")
            };
            let s0 = if slice0 { &mut ip0.slice0 } else { &mut ip0.slice1 };
            for cell_z_index in 0..=self.interp.cell_count_xz {
                let cell_z = self.interp.first_cell_z + cell_z_index;
                let block_z = cell_z * self.interp.cell_width;
                self.interp.cell_start_block_z = block_z;
                self.interp.in_cell_z = 0;
                self.interp.array_interpolation_counter += 1;
                let start = cell_z_index as usize * stride;
                fill_nether_final_slice_dispatch(
                    aot,
                    block_x,
                    block_z,
                    y_start,
                    y_step,
                    &mut s0[start..start + stride],
                );
            }
            self.interp.array_interpolation_counter += 1;
            return;
        }
        let x_idx_opt = self.range_guard.as_ref().and_then(|rg| {
            let dx = cell_x - self.interp.first_cell_x;
            (rg.populated && dx >= 0 && (dx as usize) < rg.nx).then_some(dx as usize)
        });
        if let (Some(rg), Some(x_idx)) = (self.range_guard.as_ref(), x_idx_opt) {
            // Fast copy of pre-evaluated toggle slice.
            let x_stride = rg.nz * stride;
            let src = &rg.toggle_grid[x_idx * x_stride..(x_idx + 1) * x_stride];
            let ip = &mut self.interp.interpolators[rg.toggle_ip];
            if slice0 {
                ip.slice0[..x_stride].copy_from_slice(src);
            } else {
                ip.slice1[..x_stride].copy_from_slice(src);
            }
        }
        for cell_z_index in 0..=self.interp.cell_count_xz {
            let cell_z = self.interp.first_cell_z + cell_z_index;
            self.interp.cell_start_block_z = cell_z * self.interp.cell_width;
            self.interp.in_cell_z = 0;
            self.interp.array_interpolation_counter += 1;
            let start = cell_z_index as usize * stride;
            let n_interp = self.interp.interpolators.len();

            // Compute active Y indices for `range_guard`-gated interpolators at `(x_idx, z_idx)`.
            let mut guarded_act = [0u8; 64];
            let mut guarded_len: Option<usize> = None;
            let (toggle_ip_opt, guarded_mask) = match (self.range_guard.as_ref(), x_idx_opt) {
                (Some(rg), Some(x_idx)) => {
                    let z_idx = cell_z_index as usize;
                    let mut len = 0usize;
                    let x_lo = x_idx.saturating_sub(1);
                    let x_hi = (x_idx + 1).min(rg.nx - 1);
                    let z_lo = z_idx.saturating_sub(1);
                    let z_hi = (z_idx + 1).min(rg.nz - 1);
                    let safe_min = rg.min_inc + 1e-4f32;
                    let safe_max = rg.max_exc - 1e-4f32;
                    let x_stride = rg.nz * rg.ny;
                    for y_idx in 0..rg.ny {
                        let y_lo = y_idx.saturating_sub(1);
                        let y_hi = (y_idx + 1).min(rg.ny - 1);
                        let mut active = false;
                        'nbr: for nx_i in x_lo..=x_hi {
                            let xb = nx_i * x_stride;
                            for nz_i in z_lo..=z_hi {
                                let zb = xb + nz_i * rg.ny;
                                for ny_i in y_lo..=y_hi {
                                    let v = rg.toggle_grid[zb + ny_i];
                                    if !(v >= safe_min && v <= safe_max) {
                                        active = true;
                                        break 'nbr;
                                    }
                                }
                            }
                        }
                        if active {
                            guarded_act[len] = y_idx as u8;
                            len += 1;
                        }
                    }
                    guarded_len = Some(len);
                    (Some(rg.toggle_ip), rg.guarded_mask)
                }
                _ => (None, 0),
            };

            for i in 0..n_interp {
                if toggle_ip_opt == Some(i) {
                    continue;
                }
                let is_guarded = ((guarded_mask >> i) & 1) != 0;
                if is_guarded && guarded_len == Some(0) {
                    continue;
                }
                let ip = &mut self.interp.interpolators[i];
                let (fn_i, inner) = (ip.fn_i, ip.inner);
                // Array evaluation can read the interpolator's current
                // value and cell buffer, but never either corner slice.
                let mut slice = if slice0 {
                    std::mem::take(&mut ip.slice0)
                } else {
                    std::mem::take(&mut ip.slice1)
                };
                if is_guarded && let Some(glen) = guarded_len {
                    fill_wrapped_masked(
                        &mut self.interp,
                        &self.fns[fn_i].df,
                        &self.fns[fn_i].wraps,
                        inner,
                        &guarded_act[..glen],
                        &mut slice[start..start + stride],
                    );
                } else {
                    fill_wrapped(
                        &mut self.interp,
                        &self.fns[fn_i].df,
                        &self.fns[fn_i].wraps,
                        inner,
                        &mut slice[start..start + stride],
                    );
                }
                let ip = &mut self.interp.interpolators[i];
                if slice0 {
                    ip.slice0 = slice;
                } else {
                    ip.slice1 = slice;
                }
            }
        }
        self.interp.array_interpolation_counter += 1;
    }

    /// `NoiseChunk.selectCellYZ` (`NoiseChunk`).
    pub fn select_cell_yz(&mut self, cell_y_index: i32, cell_z_index: i32) {
        self.aot_cell_uniform = None;
        let stride = (self.interp.cell_count_y + 1) as usize;
        let z0 = cell_z_index as usize * stride + cell_y_index as usize;
        let z1 = z0 + stride;
        #[cfg(feature = "vanilla-aot")]
        if self.aot_overworld.is_some() && self.interp.cell_caches.len() == 1 {
            let w = self.interp.cell_width;
            let h = self.interp.cell_height;
            let bx0 = self.interp.cell_start_block_x;
            let by0 = (cell_y_index + self.interp.cell_noise_min_y) * h;
            let bz0 = (self.interp.first_cell_z + cell_z_index) * w;
            self.interp.cell_start_block_y = by0;
            self.interp.cell_start_block_z = bz0;
            let fn_i = self.interp.cell_caches[0].fn_i;
            let beard = self.fns[fn_i]
                .df
                .beardifier()
                .filter(|b| b.overlaps_box(bx0, by0, bz0, bx0 + w - 1, by0 + h - 1, bz0 + w - 1));
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let c0 = [
                ip0.slice0[z0], ip0.slice0[z1], ip0.slice1[z0], ip0.slice1[z1],
                ip0.slice0[z0 + 1], ip0.slice0[z1 + 1], ip0.slice1[z0 + 1], ip0.slice1[z1 + 1],
            ];
            let min0 = c0[0].min(c0[1]).min(c0[2].min(c0[3])).min(c0[4].min(c0[5]).min(c0[6].min(c0[7])));
            let max0 = c0[0].max(c0[1]).max(c0[2].max(c0[3])).max(c0[4].max(c0[5]).max(c0[6].max(c0[7])));
            let n1_safe = |v: f32| v >= -999_999.0f32 && v <= -1e-4f32;
            let n1_corners_neg = n1_safe(ip1.slice0[z0])
                && n1_safe(ip1.slice0[z1])
                && n1_safe(ip1.slice1[z0])
                && n1_safe(ip1.slice1[z1])
                && n1_safe(ip1.slice0[z0 + 1])
                && n1_safe(ip1.slice0[z1 + 1])
                && n1_safe(ip1.slice1[z0 + 1])
                && n1_safe(ip1.slice1[z1 + 1]);
            let n1_all_neg = max0 <= -0.320f32 || n1_corners_neg;

            let dst_last_idx = self.interp.cell_caches[0].values.len() as i32 - 1;
            macro_rules! finish_aot_meta {
                () => {{
                    self.interp.in_cell_x = w - 1;
                    self.interp.in_cell_y = 0;
                    self.interp.in_cell_z = w - 1;
                    self.interp.array_index = dst_last_idx;
                    self.interp.array_interpolation_counter += 2;
                    self.interp.filling_cell = false;
                }};
            }
            if beard.is_none() {
                // Fast Path A/B: uniform all-air (`max0 <= -1.0` or sky cell above `sky_prune_above_y`).
                if max0 <= -1.0f32 || (max0 <= 0.0f32 && by0 > self.sky_prune_above_y) {
                    const SQUEEZE_NEG1: f32 = -11.0f32 / 24.0f32;
                    if by0 <= self.sky_prune_above_y {
                        self.interp.cell_caches[0].values.fill(SQUEEZE_NEG1);
                    }
                    self.aot_cell_uniform = Some(SQUEEZE_NEG1);
                    finish_aot_meta!();
                    return;
                }
                // Fast Path C: uniform all-solid non-noodle cell (`min0 >= 1.0 && n1_all_neg`).
                if min0 >= 1.0f32 && n1_all_neg {
                    const SQUEEZE_POS1: f32 = 11.0f32 / 24.0f32;
                    if self.sky_prune_above_y == i32::MAX {
                        self.interp.cell_caches[0].values.fill(SQUEEZE_POS1);
                    }
                    self.aot_cell_uniform = Some(SQUEEZE_POS1);
                    finish_aot_meta!();
                    return;
                }
                // Fast Path D: non-noodle cell (~97% of remaining cells): interpolate ONLY `ip0`.
                if n1_all_neg {
                    ip0.noise000 = c0[0]; ip0.noise001 = c0[1]; ip0.noise100 = c0[2]; ip0.noise101 = c0[3];
                    ip0.noise010 = c0[4]; ip0.noise011 = c0[5]; ip0.noise110 = c0[6]; ip0.noise111 = c0[7];
                    fill_interpolated_cell(ip0, w, h);
                    fill_overworld_final_cell_squeeze_only_dispatch(
                        &self.interp.interpolators[0].cell_values,
                        &mut self.interp.cell_caches[0].values,
                    );
                    finish_aot_meta!();
                    return;
                }
                // Fast Path E: active noodle cell (~3% of cells): full 5-interpolator combine.
                for ip in [ip0, ip1, ip2, ip3, ip4] {
                    ip.noise000 = ip.slice0[z0]; ip.noise001 = ip.slice0[z1];
                    ip.noise100 = ip.slice1[z0]; ip.noise101 = ip.slice1[z1];
                    ip.noise010 = ip.slice0[z0 + 1]; ip.noise011 = ip.slice0[z1 + 1];
                    ip.noise110 = ip.slice1[z0 + 1]; ip.noise111 = ip.slice1[z1 + 1];
                    fill_interpolated_cell(ip, w, h);
                }
                let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_slice() else {
                    unreachable!()
                };
                fill_overworld_final_cell_no_beardifier_dispatch(
                    &ip0.cell_values,
                    &ip1.cell_values,
                    &ip2.cell_values,
                    &ip3.cell_values,
                    &ip4.cell_values,
                    &mut self.interp.cell_caches[0].values,
                );
                finish_aot_meta!();
                return;
            }
            // Beardifier present: always interpolate `ip0` and `ip1`, skip `ip2..4` when `n1_corners_neg`.
            let b = beard.unwrap();
            let skip_mask: u64 = if n1_corners_neg { 0b11100 } else { 0 };
            for (i, ip) in [ip0, ip1, ip2, ip3, ip4].into_iter().enumerate() {
                if ((skip_mask >> i) & 1) != 0 {
                    continue;
                }
                ip.noise000 = ip.slice0[z0]; ip.noise001 = ip.slice0[z1];
                ip.noise100 = ip.slice1[z0]; ip.noise101 = ip.slice1[z1];
                ip.noise010 = ip.slice0[z0 + 1]; ip.noise011 = ip.slice0[z1 + 1];
                ip.noise110 = ip.slice1[z0 + 1]; ip.noise111 = ip.slice1[z1 + 1];
                fill_interpolated_cell(ip, w, h);
            }
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_slice() else {
                unreachable!()
            };
            worldgen_vanilla_aot::fill_overworld_final_cell_with_beardifier(
                &ip0.cell_values,
                &ip1.cell_values,
                &ip2.cell_values,
                &ip3.cell_values,
                &ip4.cell_values,
                bx0,
                by0,
                bz0,
                w,
                h,
                |bx, by, bz| b.compute(bx, by, bz) as f32,
                &mut self.interp.cell_caches[0].values,
            );
            finish_aot_meta!();
            return;
        }

        let skip_mask = if let Some(rg) = self.range_guard.as_ref() {
            let ip = &self.interp.interpolators[rg.toggle_ip];
            let safe_min = rg.min_inc + 1e-4f32;
            let safe_max = rg.max_exc - 1e-4f32;
            let corners = [
                ip.slice0[z0],
                ip.slice0[z1],
                ip.slice1[z0],
                ip.slice1[z1],
                ip.slice0[z0 + 1],
                ip.slice0[z1 + 1],
                ip.slice1[z0 + 1],
                ip.slice1[z1 + 1],
            ];
            if corners.iter().all(|&v| v >= safe_min && v <= safe_max) {
                rg.guarded_mask
            } else {
                0
            }
        } else {
            0
        };
        for (i, ip) in self.interp.interpolators.iter_mut().enumerate() {
            if ((skip_mask >> i) & 1) != 0 {
                continue;
            }
            ip.noise000 = ip.slice0[z0];
            ip.noise001 = ip.slice0[z1];
            ip.noise100 = ip.slice1[z0];
            ip.noise101 = ip.slice1[z1];
            ip.noise010 = ip.slice0[z0 + 1];
            ip.noise011 = ip.slice0[z1 + 1];
            ip.noise110 = ip.slice1[z0 + 1];
            ip.noise111 = ip.slice1[z1 + 1];
            fill_interpolated_cell(ip, self.interp.cell_width, self.interp.cell_height);
        }
        self.interp.filling_cell = true;
        self.interp.cell_start_block_y =
            (cell_y_index + self.interp.cell_noise_min_y) * self.interp.cell_height;
        self.interp.cell_start_block_z =
            (self.interp.first_cell_z + cell_z_index) * self.interp.cell_width;
        self.interp.array_interpolation_counter += 1;

        let w = self.interp.cell_width;
        let h = self.interp.cell_height;
        let n_caches = self.interp.cell_caches.len();
        #[cfg(feature = "vanilla-aot")]
        if self.aot_overworld.is_some() && n_caches == 1 {
            let fn_i = self.interp.cell_caches[0].fn_i;
            let bx0 = self.interp.cell_start_block_x;
            let by0 = self.interp.cell_start_block_y;
            let bz0 = self.interp.cell_start_block_z;
            let beard = self.fns[fn_i]
                .df
                .beardifier()
                .filter(|b| b.overlaps_box(bx0, by0, bz0, bx0 + w - 1, by0 + h - 1, bz0 + w - 1));
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let dst = &mut self.interp.cell_caches[0].values;
            match beard {
                None => fill_overworld_final_cell_no_beardifier_dispatch(
                    &ip0.cell_values,
                    &ip1.cell_values,
                    &ip2.cell_values,
                    &ip3.cell_values,
                    &ip4.cell_values,
                    dst,
                ),
                Some(b) => worldgen_vanilla_aot::fill_overworld_final_cell_with_beardifier(
                    &ip0.cell_values,
                    &ip1.cell_values,
                    &ip2.cell_values,
                    &ip3.cell_values,
                    &ip4.cell_values,
                    self.interp.cell_start_block_x,
                    self.interp.cell_start_block_y,
                    self.interp.cell_start_block_z,
                    w,
                    h,
                    |bx, by, bz| b.compute(bx, by, bz) as f32,
                    dst,
                ),
            }
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_y = 0;
            self.interp.in_cell_z = w - 1;
            self.interp.array_index = dst.len() as i32 - 1;
            self.interp.array_interpolation_counter += 1;
            self.interp.filling_cell = false;
            return;
        }
        #[cfg(feature = "vanilla-aot")]
        if self.aot_nether.is_some() && n_caches == 1 {
            let fn_i = self.interp.cell_caches[0].fn_i;
            let bx0 = self.interp.cell_start_block_x;
            let by0 = self.interp.cell_start_block_y;
            let bz0 = self.interp.cell_start_block_z;
            let beard = self.fns[fn_i]
                .df
                .beardifier()
                .filter(|b| b.overlaps_box(bx0, by0, bz0, bx0 + w - 1, by0 + h - 1, bz0 + w - 1));
            let [ip0] = self.interp.interpolators.as_slice() else {
                unreachable!("vanilla nether always has 1 interpolator")
            };
            let dst = &mut self.interp.cell_caches[0].values;
            match beard {
                None => fill_nether_final_cell_no_beardifier_dispatch(
                    &ip0.cell_values,
                    dst,
                ),
                Some(b) => worldgen_vanilla_aot::fill_nether_final_cell_with_beardifier(
                    &ip0.cell_values,
                    self.interp.cell_start_block_x,
                    self.interp.cell_start_block_y,
                    self.interp.cell_start_block_z,
                    w,
                    h,
                    |bx, by, bz| b.compute(bx, by, bz) as f32,
                    dst,
                ),
            }
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_y = 0;
            self.interp.in_cell_z = w - 1;
            self.interp.array_index = dst.len() as i32 - 1;
            self.interp.array_interpolation_counter += 1;
            self.interp.filling_cell = false;
            return;
        }
        for c in 0..n_caches {
            let fn_i = self.interp.cell_caches[c].fn_i;
            let inner = self.interp.cell_caches[c].inner;
            let fillable = self.interp.cell_caches[c].fillable;
            // This cache wraps an acyclic field; only its descendants can
            // be sampled while the output storage is detached.
            let mut values = std::mem::take(&mut self.interp.cell_caches[c].values);
            if fillable {
                // Node-major over the cell: the same values as the point walk below (`cell_fillable`).
                let points = std::mem::replace(
                    &mut self.interp.cell_points,
                    std::borrow::Cow::Borrowed(&[]),
                );
                let w_fn = &self.fns[fn_i];
                fill_cell_node(&mut self.interp, &w_fn.df, &w_fn.wraps, inner, &points, &mut values);
                if let Some(&[x, y, z]) = points.last() {
                    self.interp.in_cell_x = x;
                    self.interp.in_cell_y = y;
                    self.interp.in_cell_z = z;
                    self.interp.array_index = points.len() as i32 - 1;
                }
                self.interp.cell_points = points;
            } else {
                let mut array_index = 0i32;
                for y in (0..h).rev() {
                    self.interp.in_cell_y = y;
                    for x in 0..w {
                        self.interp.in_cell_x = x;
                        for z in 0..w {
                            self.interp.in_cell_z = z;
                            self.interp.array_index = array_index;
                            let ctx = self.interp.ctx();
                            values[array_index as usize] = self.eval_fn(fn_i, inner, ctx);
                            array_index += 1;
                        }
                    }
                }
            }
            self.interp.cell_caches[c].values = values;
        }

        self.interp.array_interpolation_counter += 1;
        self.interp.filling_cell = false;
    }

    /// `NoiseChunk.updateForY` (`NoiseChunk`).
    /// `NoiseChunk.updateForY` (`NoiseChunk`): records the in-cell y. The interpolated value is taken at
    /// [`NoiseChunk::update_for_z`], which has all three in-cell offsets.
    pub fn update_for_y(&mut self, pos_y: i32) {
        self.interp.in_cell_y = pos_y - self.interp.cell_start_block_y;
    }

    /// `NoiseChunk.updateForX` (`NoiseChunk`): records the in-cell x.
    pub fn update_for_x(&mut self, pos_x: i32) {
        self.interp.in_cell_x = pos_x - self.interp.cell_start_block_x;
    }

    /// Record the in-cell Z offset and flat cell index for [`Self::get_interpolated_state`] and any interpolator
    /// sampled inside the block walk (`NoiseChunk`).
    #[inline]
    pub fn update_for_z(&mut self, pos_z: i32) {
        self.interp.in_cell_z = pos_z - self.interp.cell_start_block_z;
        self.interp.interpolation_counter += 1;
        self.interp.cell_index = (((self.interp.cell_height - 1 - self.interp.in_cell_y)
            * self.interp.cell_width
            + self.interp.in_cell_x)
            * self.interp.cell_width
            + self.interp.in_cell_z) as usize;
    }

    /// `NoiseChunk.stopInterpolation` (`NoiseChunk`).
    pub fn stop_interpolation(&mut self) {
        if !self.interp.interpolating {
            panic!("Starting interpolation twice");
        }
        self.interp.interpolating = false;
        self.aot_cell_uniform = None;
        #[cfg(feature = "vanilla-aot")]
        if let Some(slices) = self.aot_chunk_slices.take() {
            AOT_CHUNK_SLICES_TLS.with(|slot| {
                *slot.borrow_mut() = Some(slices);
            });
        }
    }

    /// `NoiseChunk.swapSlices` (`NoiseChunk`).
    pub fn swap_slices(&mut self) {
        for ip in &mut self.interp.interpolators {
            std::mem::swap(&mut ip.slice0, &mut ip.slice1);
        }
    }

    /// Diagnostic: the eight input corners of every cell of the final density's interpolated layer over the chunk
    /// volume (`fillCell`'s v000..v111 per cell origin).
    pub fn final_cell_corners(&self) -> Vec<((i32, i32, i32), [f32; 8])> {
        let v = self.volume;
        let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
        let ys: Vec<i32> = (v.min_y..=v.max_y).collect();
        let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
        let (fn_i, root) = self.final_field;
        let df = &self.fns[fn_i].df;
        let view = self.interp.blend.as_deref().map(BlendView);
        let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
        df.cell_corners(df.layer_of(root), &xs, &ys, &zs, blend)
    }

    /// The final density over the whole chunk volume through the volume path (`sampleVolume`,
    /// `InterpolatedFunction`: corners, then `fillCell`'s trilinear fill), in the order
    /// `doFill` reads its buffer (z, then x, then y). Diagnostic: the generator's `doFill` uses the per-block path,
    /// which is about 40% faster for the same blocks (the volume path evaluates every corner of the chunk).
    pub fn final_density_volume_grid(&self) -> Vec<f32> {
        let v = self.volume;
        let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
        let ys: Vec<i32> = (v.min_y..=v.max_y).collect();
        let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
        let (fn_i, root) = self.final_field;
        let df = &self.fns[fn_i].df;
        let view = self.interp.blend.as_deref().map(BlendView);
        let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
        df.sample_cell_column_with(df.layer_of(root), &xs, &ys, &zs, blend)
    }

    /// The final density (`doFill`'s `densityBuffer` value: after the blend and the interpolation, before
    /// the aquifer) of the block the last [`NoiseChunk::get_interpolated_state`] call computed.
    pub fn last_density(&self) -> f32 {
        self.last_density
    }

    /// `NoiseBasedChunkGenerator.doFill` (`NoiseBasedChunkGenerator`):
    /// read final density and reuse one chunk aquifer across every block.
    #[inline]
    pub fn get_interpolated_state(&mut self) -> Option<BlockState> {
        let p = &self.interp;
        let ctx = p.ctx();
        let x = p.in_cell_x;
        let y = p.in_cell_y;
        let z = p.in_cell_z;
        let w = p.cell_width;
        let h = p.cell_height;
        let density = if p.interpolating
            && (x as u32) < (w as u32)
            && (y as u32) < (h as u32)
            && (z as u32) < (w as u32)
        {
            let idx = (((h - 1 - y) * w + x) * w + z) as usize;
            p.cell_caches[self.full_cache].values[idx]
        } else {
            let c = self.full_cache;
            let fn_i = self.interp.cell_caches[c].fn_i;
            cell_compute(
                &mut self.interp,
                &self.fns[fn_i].df,
                &self.fns[fn_i].wraps,
                c,
                ctx,
            )
        };
        self.last_density = density;
        match &mut self.aquifer {
            Aquifer::Disabled(p) => disabled_substance(density as f64, ctx, *p),
            Aquifer::Noise(a) => {
                let mut host = AquiferHost {
                    interp: &mut self.interp,
                    fns: &self.fns,
                    barrier: a.barrier_fn,
                    flood: a.floodedness_fn,
                    spread: a.spread_fn,
                    lava: a.lava_fn,
                    direct: self.direct_aquifer_noises,
                    prelim_df: &self.prelim_df,
                    #[cfg(feature = "vanilla-aot")]
                    aot_overworld: self.aot_overworld.as_deref(),
                    prelim_cache: &self.prelim_cache,
                };
                a.compute_substance_generic(ctx, density as f64, &mut host)
            }
        }
    }

    /// Direct-section cell fill for `fill_into`, handling all-air sky cells,
    /// all-solid cells, and mixed cells without per-block wrapper dispatch.
    /// Returns `false` if cell geometry crosses a section boundary or exceeds
    /// the 256-block stack buffer so the caller falls back to the generic loop.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill_selected_cell_fast(
        &mut self,
        out: &mut crate::chunk::ProtoChunkSections,
        cell_start_x: i32,
        cell_base_y: i32,
        cell_start_z: i32,
        default_block: BlockState,
        default_not_air: bool,
        default_blocks_motion: bool,
        default_has_fluid: bool,
    ) -> bool {
        let p = &self.interp;
        if !p.interpolating {
            return false;
        }
        let w = p.cell_width;
        let h = p.cell_height;
        let vals_len = (w * w * h) as usize;
        if vals_len == 0 || vals_len > 256 {
            return false;
        }
        let cell_top_y = cell_base_y + h - 1;
        let Some(sec_idx) = out.section_index_of(cell_base_y) else {
            return false;
        };
        if out.section_index_of(cell_top_y) != Some(sec_idx) {
            return false;
        }
        let vals = &p.cell_caches[self.full_cache].values;
        if vals.len() < vals_len {
            return false;
        }
        let vals = &vals[..vals_len];

        let air_cutoff_y = match &self.aquifer {
            Aquifer::Noise(a) => a.skip_sampling_above_y().max(a.global.sea_level - 1),
            Aquifer::Disabled(fp) => fp.sea_level - 1,
        };

        // Scan cell density signs once (128 floats = 512 B, hot in L1), or skip
        // scanning completely when AOT proved the cell has uniform density.
        let (any_pos, all_pos, last_d) = if let Some(u) = self.aot_cell_uniform {
            let pos = u > 0.0;
            (pos, pos, u)
        } else {
            let mut any_pos = false;
            let mut all_pos = true;
            for &d in vals {
                let pos = d > 0.0;
                any_pos |= pos;
                all_pos &= pos;
            }
            (any_pos, all_pos, vals[vals_len - 1])
        };

        let base_counter = self.interp.interpolation_counter;

        // Fast path 1: all-air sky cell above aquifer and sea level.
        if !any_pos && cell_base_y > air_cutoff_y {
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        let lx0 = (cell_start_x & 15) as usize;
        let lz0 = (cell_start_z & 15) as usize;
        let ly0 = (cell_base_y & 15) as usize;
        let w_u = w as usize;
        let h_u = h as usize;
        let min_y = out.min_y;
        let air = BlockState::AIR;

        // Fast path 2: all-solid cell (every block is `default_block`, no fluid schedule).
        if all_pos {
            if default_block != air {
                let raw = default_block.0;
                let sec = out.section_mut(sec_idx);
                for ly in ly0..ly0 + h_u {
                    let y_off = ly << 8;
                    for lz in lz0..lz0 + w_u {
                        let row = y_off | (lz << 4) | lx0;
                        sec[row..row + w_u].fill(raw);
                    }
                }
                for lz in lz0..lz0 + w_u {
                    let col_base = lz << 4;
                    for lx in lx0..lx0 + w_u {
                        let col = col_base + lx;
                        crate::chunk::heightmap_update(
                            &mut out.world_surface_wg[col],
                            min_y,
                            cell_top_y,
                            default_not_air,
                        );
                        crate::chunk::heightmap_update(
                            &mut out.ocean_floor_wg[col],
                            min_y,
                            cell_top_y,
                            default_blocks_motion,
                        );
                    }
                }
            }
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        // Fast path 2B/2C/2D: certify whether every `d <= 0.0` block in this cell
        // has a Y-only fluid state with `should_schedule == false` (no barriers,
        // no fluid updates). Covers Disabled (Nether/End), cells above
        // `skip_sampling_above_y` (oceans/coastal sky), cells below deep lava
        // cutoff, and single-anchor Voronoi-certified uniform cells.
        enum UniformFluid {
            Global(FluidPicker),
            Fixed(crate::aquifer::FluidStatus),
            SplitY {
                split_y: i32,
                lo: crate::aquifer::FluidStatus,
                hi: crate::aquifer::FluidStatus,
            },
            Lava(BlockState),
        }
        impl UniformFluid {
            #[inline(always)]
            fn state_at(&self, pos_y: i32, air: BlockState) -> BlockState {
                match *self {
                    UniformFluid::Global(fp) => fp.compute_fluid(0, pos_y, 0).at(pos_y, air),
                    UniformFluid::Fixed(s) => s.at(pos_y, air),
                    UniformFluid::SplitY { split_y, lo, hi } => {
                        (if pos_y < split_y { lo } else { hi }).at(pos_y, air)
                    }
                    UniformFluid::Lava(lava) => lava,
                }
            }
        }

        let uniform_fluid = match &mut self.aquifer {
            Aquifer::Disabled(fp) => Some(UniformFluid::Global(*fp)),
            Aquifer::Noise(a) => {
                if cell_base_y > a.skip_sampling_above_y() {
                    Some(UniformFluid::Global(a.global))
                } else if cell_top_y < (-54).min(a.global.sea_level) {
                    Some(UniformFluid::Lava(a.global.lava))
                } else {
                    let mut host = AquiferHost {
                        interp: &mut self.interp,
                        fns: &self.fns,
                        barrier: a.barrier_fn,
                        flood: a.floodedness_fn,
                        spread: a.spread_fn,
                        lava: a.lava_fn,
                        direct: self.direct_aquifer_noises,
                        prelim_df: &self.prelim_df,
                        #[cfg(feature = "vanilla-aot")]
                        aot_overworld: self.aot_overworld.as_deref(),
                        prelim_cache: &self.prelim_cache,
                    };
                    a.try_uniform_cell_status(
                        cell_start_x,
                        cell_base_y,
                        cell_start_z,
                        w,
                        h,
                        &mut host,
                    )
                    .map(|u| match u {
                        crate::aquifer::UniformCellStatus::Uniform(s) => UniformFluid::Fixed(s),
                        crate::aquifer::UniformCellStatus::SplitY { split_y, lo, hi } => {
                            UniformFluid::SplitY { split_y, lo, hi }
                        }
                    })
                }
            }
        };

        if let Some(uf) = uniform_fluid {
            if !any_pos {
                // Entire cell has `d <= 0.0`: bulk-fill per Y-layer and update
                // heightmaps at most once per column.
                let mut top_not_air = i32::MIN;
                let mut top_blocks_motion = i32::MIN;
                {
                    let sec = out.section_mut(sec_idx);
                    for y_in_cell in (0..h).rev() {
                        let pos_y = cell_base_y + y_in_cell;
                        let state = uf.state_at(pos_y, air);
                        if state != air {
                            let raw = state.0;
                            let y_off = ((pos_y as usize) & 15) << 8;
                            for lz in lz0..lz0 + w_u {
                                let row = y_off | (lz << 4) | lx0;
                                sec[row..row + w_u].fill(raw);
                            }
                            if top_not_air == i32::MIN && !state.is_air() {
                                top_not_air = pos_y;
                            }
                            if top_blocks_motion == i32::MIN && state.physics().blocks_motion {
                                top_blocks_motion = pos_y;
                            }
                        }
                    }
                }
                if top_not_air != i32::MIN {
                    for lz in lz0..lz0 + w_u {
                        let col_base = lz << 4;
                        for lx in lx0..lx0 + w_u {
                            crate::chunk::heightmap_update(
                                &mut out.world_surface_wg[col_base + lx],
                                min_y,
                                top_not_air,
                                true,
                            );
                        }
                    }
                }
                if top_blocks_motion != i32::MIN {
                    for lz in lz0..lz0 + w_u {
                        let col_base = lz << 4;
                        for lx in lx0..lx0 + w_u {
                            crate::chunk::heightmap_update(
                                &mut out.ocean_floor_wg[col_base + lx],
                                min_y,
                                top_blocks_motion,
                                true,
                            );
                        }
                    }
                }
            } else {
                // Mixed cell with certified Y-only fluid (`should_schedule == false`):
                // zero `compute_substance` calls.
                let cell_above_top = cell_base_y + h;
                let mut need_hm = false;
                for lz in lz0..lz0 + w_u {
                    let cb = lz << 4;
                    for lx in lx0..lx0 + w_u {
                        let col = cb + lx;
                        if out.world_surface_wg[col] < cell_above_top
                            || out.ocean_floor_wg[col] < cell_above_top
                        {
                            need_hm = true;
                        }
                    }
                }
                let vals = &self.interp.cell_caches[self.full_cache].values[..vals_len];
                let mut idx = 0usize;
                if !need_hm && default_block != air {
                    let sec = out.section_mut(sec_idx);
                    let default_raw = default_block.0;
                    for y_in_cell in (0..h).rev() {
                        let pos_y = cell_base_y + y_in_cell;
                        let y_off = ((pos_y as usize) & 15) << 8;
                        let fluid_state = uf.state_at(pos_y, air);
                        if fluid_state != air {
                            let fluid_raw = fluid_state.0;
                            for x_in_cell in 0..w {
                                let lx = ((cell_start_x + x_in_cell) & 15) as usize;
                                for z_in_cell in 0..w {
                                    let d = vals[idx];
                                    idx += 1;
                                    let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                    sec[y_off | (lz << 4) | lx] =
                                        if d > 0.0 { default_raw } else { fluid_raw };
                                }
                            }
                        } else {
                            for x_in_cell in 0..w {
                                let lx = ((cell_start_x + x_in_cell) & 15) as usize;
                                for z_in_cell in 0..w {
                                    let d = vals[idx];
                                    idx += 1;
                                    if d > 0.0 {
                                        let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                        sec[y_off | (lz << 4) | lx] = default_raw;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for y_in_cell in (0..h).rev() {
                        let pos_y = cell_base_y + y_in_cell;
                        let y_off = ((pos_y as usize) & 15) << 8;
                        let fluid_state = uf.state_at(pos_y, air);
                        let fluid_non_air = fluid_state != air;
                        let (fluid_not_air, fluid_blocks_motion) = if fluid_non_air {
                            if fluid_state == default_block {
                                (default_not_air, default_blocks_motion)
                            } else {
                                let ph = fluid_state.physics();
                                (!fluid_state.is_air(), ph.blocks_motion)
                            }
                        } else {
                            (false, false)
                        };
                        for x_in_cell in 0..w {
                            let lx = ((cell_start_x + x_in_cell) & 15) as usize;
                            for z_in_cell in 0..w {
                                let d = vals[idx];
                                idx += 1;
                                if d > 0.0 {
                                    if default_block != air {
                                        let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                        out.section_mut(sec_idx)[y_off | (lz << 4) | lx] =
                                            default_block.0;
                                        let col = lx + (lz << 4);
                                        crate::chunk::heightmap_update(
                                            &mut out.world_surface_wg[col],
                                            min_y,
                                            pos_y,
                                            default_not_air,
                                        );
                                        crate::chunk::heightmap_update(
                                            &mut out.ocean_floor_wg[col],
                                            min_y,
                                            pos_y,
                                            default_blocks_motion,
                                        );
                                    }
                                } else if fluid_non_air {
                                    let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                    out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = fluid_state.0;
                                    let col = lx + (lz << 4);
                                    crate::chunk::heightmap_update(
                                        &mut out.world_surface_wg[col],
                                        min_y,
                                        pos_y,
                                        fluid_not_air,
                                    );
                                    crate::chunk::heightmap_update(
                                        &mut out.ocean_floor_wg[col],
                                        min_y,
                                        pos_y,
                                        fluid_blocks_motion,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        // Fast path 3: non-uniform Aquifer::Noise cell — copy densities to stack
        // and hoist AquiferHost + AVX2 dispatch outside the 128-block loop.
        let mut cell_vals = [0.0f32; 256];
        cell_vals[..vals_len].copy_from_slice(&self.interp.cell_caches[self.full_cache].values[..vals_len]);

        let Aquifer::Noise(a) = &mut self.aquifer else {
            unreachable!("Aquifer::Disabled handled by uniform_fluid fast path");
        };
        let mut host = AquiferHost {
            interp: &mut self.interp,
            fns: &self.fns,
            barrier: a.barrier_fn,
            flood: a.floodedness_fn,
            spread: a.spread_fn,
            lava: a.lava_fn,
            direct: self.direct_aquifer_noises,
            prelim_df: &self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld: self.aot_overworld.as_deref(),
            prelim_cache: &self.prelim_cache,
        };
        #[cfg(target_arch = "x86_64")]
        let use_avx512 = crate::has_fast_avx512();
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = {
            #[cfg(target_feature = "avx2")]
            {
                true
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                std::arch::is_x86_feature_detected!("avx2")
            }
        };

        let cell_above_top = cell_base_y + h;
        let mut need_hm = false;
        for lz in lz0..lz0 + w_u {
            let cb = lz << 4;
            for lx in lx0..lx0 + w_u {
                let col = cb + lx;
                if out.world_surface_wg[col] < cell_above_top
                    || out.ocean_floor_wg[col] < cell_above_top
                {
                    need_hm = true;
                }
            }
        }
        let mut idx = 0usize;
        for y_in_cell in (0..h).rev() {
            let pos_y = cell_base_y + y_in_cell;
            let y_off = ((pos_y as usize) & 15) << 8;
            for x_in_cell in 0..w {
                let pos_x = cell_start_x + x_in_cell;
                let lx = (pos_x & 15) as usize;
                for z_in_cell in 0..w {
                    let d = cell_vals[idx];
                    idx += 1;
                    if d > 0.0 {
                        if default_block != air {
                            let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                            out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = default_block.0;
                            if need_hm {
                                let col = lx + (lz << 4);
                                crate::chunk::heightmap_update(
                                    &mut out.world_surface_wg[col],
                                    min_y,
                                    pos_y,
                                    default_not_air,
                                );
                                crate::chunk::heightmap_update(
                                    &mut out.ocean_floor_wg[col],
                                    min_y,
                                    pos_y,
                                    default_blocks_motion,
                                );
                            }
                        }
                        continue;
                    }
                    if pos_y > air_cutoff_y {
                        continue;
                    }
                    let pos_z = cell_start_z + z_in_cell;
                    host.interp.in_cell_y = y_in_cell;
                    host.interp.in_cell_x = x_in_cell;
                    host.interp.in_cell_z = z_in_cell;
                    host.interp.cell_index = idx - 1;
                    host.interp.interpolation_counter = base_counter + idx as i64;
                    let ctx = FunctionContext::new(pos_x, pos_y, pos_z);
                    #[cfg(target_arch = "x86_64")]
                    let state_opt = if use_avx512 {
                        unsafe { a.compute_substance_avx512_generic(ctx, d as f64, &mut host) }
                    } else if use_avx2 {
                        unsafe { a.compute_substance_avx2_generic(ctx, d as f64, &mut host) }
                    } else {
                        a.compute_substance_scalar_generic(ctx, d as f64, &mut host)
                    };
                    #[cfg(not(target_arch = "x86_64"))]
                    let state_opt = a.compute_substance_scalar_generic(ctx, d as f64, &mut host);
                    let schedule = a.should_schedule_fluid_update();
                    let state = state_opt.unwrap_or(default_block);
                    if state != air {
                        let lz = (pos_z & 15) as usize;
                        out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = state.0;
                        if need_hm {
                            let col = lx + (lz << 4);
                            let (not_air, blocks_motion, has_fluid) = if state == default_block {
                                (default_not_air, default_blocks_motion, default_has_fluid)
                            } else {
                                let ph = state.physics();
                                (!state.is_air(), ph.blocks_motion, ph.has_fluid)
                            };
                            crate::chunk::heightmap_update(
                                &mut out.world_surface_wg[col],
                                min_y,
                                pos_y,
                                not_air,
                            );
                            crate::chunk::heightmap_update(
                                &mut out.ocean_floor_wg[col],
                                min_y,
                                pos_y,
                                blocks_motion,
                            );
                            if schedule && has_fluid {
                                out.post_processing.push((pos_x, pos_y, pos_z));
                            }
                        } else if schedule {
                            let has_fluid = if state == default_block {
                                default_has_fluid
                            } else {
                                state.physics().has_fluid
                            };
                            if has_fluid {
                                out.post_processing.push((pos_x, pos_y, pos_z));
                            }
                        }
                    }
                }
            }
        }
        host.interp.in_cell_y = 0;
        host.interp.in_cell_x = w - 1;
        host.interp.in_cell_z = w - 1;
        host.interp.cell_index = vals_len - 1;
        host.interp.interpolation_counter = base_counter + vals_len as i64;
        self.last_density = last_d;
        if last_d > 0.0 || cell_base_y > air_cutoff_y {
            a.clear_should_schedule();
        }
        true
    }
}

fn eval_fn_parts(
    interp: &mut NoiseInterp,
    fns: &[WrappedFn],
    fn_i: usize,
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    let w = &fns[fn_i];
    eval_wrapped(interp, &w.df, &w.wraps, idx, ctx)
}

fn prelim_eval(
    blend_state: Option<&BlendState>,
    prelim_df: &DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&crate::random_state::OverworldAotNoises>,
    qx: i32,
    qz: i32,
) -> i32 {
    #[cfg(feature = "vanilla-aot")]
    if blend_state.is_none() {
        if let Some(aot) = aot_overworld {
            return mth::floor_f32(worldgen_vanilla_aot::eval_overworld_preliminary_surface_level(
                aot, qx, qz,
            ));
        }
    }
    // The aquifer's `surface_level` is the raw `preliminary_surface_level` input,
    // not the `interpolated` wrapper (`aquifers.surface_level`, `Aquifer`).
    // `compute_volume` strips the `interpolated` node (`eval_volume`), so this is the
    // raw point sample that `Mth.floor(sampleValue(...))` takes there. The chunk's blend
    // applies (the preliminary surface is a sampler of the same context, NoiseChunk).
    let view = blend_state.map(BlendView);
    let blend = view.as_ref().map(|v| v as &dyn BlendSamples);
    mth::floor_f32(prelim_df.compute_volume_with(FunctionContext::new(qx, 0, qz), blend))
}

/// The blend of one chunk as the density trees read it (`density::BlendSamples`).
struct BlendView<'a>(&'a BlendState);

impl BlendSamples for BlendView<'_> {
    fn alpha(&self, x: i32, z: i32) -> f32 {
        self.0.output.alpha(&self.0.blender, x, z)
    }

    fn offset(&self, x: i32, z: i32) -> f32 {
        self.0.output.offset(&self.0.blender, x, z)
    }

    fn density(&self, x: i32, y: i32, z: i32, input: f32) -> f32 {
        self.0.blender.blend_density(x, y, z, input)
    }
}

/// `NoiseChunk.preliminarySurfaceLevel` (`NoiseChunk`) through the bounded
/// shared 2D lazy pages and the chunk-local 4×4 page front (`EG1` + `FG3` +
/// `H1`). Only a local page miss takes a shard lock; an unpopulated column on
/// a pinned page computes once through its cell's `OnceLock`.
fn prelim_cached(
    interp: &mut NoiseInterp,
    shared: &PrelimCache,
    prelim_df: &DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&crate::random_state::OverworldAotNoises>,
    qx: i32,
    qz: i32,
) -> i32 {
    let key = column_as_long(qx, qz);
    let NoiseInterp { blend, prelim_window, .. } = interp;
    let blend_state = blend.as_deref();
    prelim_window.get_or_init(shared, key, || {
        prelim_eval(
            blend_state,
            prelim_df,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld,
            qx,
            qz,
        )
    })
}

struct AquiferHost<'a> {
    interp: &'a mut NoiseInterp,
    fns: &'a [WrappedFn],
    barrier: (usize, u32),
    flood: (usize, u32),
    spread: (usize, u32),
    lava: (usize, u32),
    direct: [Option<(usize, u32, f64, f64)>; 4],
    prelim_df: &'a DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&'a crate::random_state::OverworldAotNoises>,
    prelim_cache: &'a std::sync::Arc<PrelimCache>,
}

impl AquiferSampler for AquiferHost<'_> {
    #[inline(always)]
    fn eval(&mut self, which: AquiferNoise, ctx: FunctionContext) -> f32 {
        let ch = match which {
            AquiferNoise::Barrier => 0,
            AquiferNoise::Floodedness => 1,
            AquiferNoise::Spread => 2,
            AquiferNoise::Lava => 3,
        };
        if let Some((fn_i, noise_idx, xz_scale, y_scale)) = self.direct[ch] {
            return self.fns[fn_i].df.noise_stack(noise_idx).get(
                ctx.x as f64 * xz_scale,
                ctx.y as f64 * y_scale,
                ctx.z as f64 * xz_scale,
            );
        }
        let (fn_i, idx) = match which {
            AquiferNoise::Barrier => self.barrier,
            AquiferNoise::Floodedness => self.flood,
            AquiferNoise::Spread => self.spread,
            AquiferNoise::Lava => self.lava,
        };
        eval_fn_parts(self.interp, self.fns, fn_i, idx, ctx)
    }

    fn prelim(&mut self, x: i32, z: i32) -> i32 {
        let qx = (x >> 2) << 2;
        let qz = (z >> 2) << 2;
        prelim_cached(
            self.interp,
            self.prelim_cache,
            self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            self.aot_overworld,
            qx,
            qz,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_reuses_corner_cell_and_addition_buffers() {
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let mut noise = NoiseChunk::new(
            &rs, -1, 0, -64, 384, 4, 8, false,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let slices: Vec<_> = noise.interp.interpolators.iter()
            .map(|i| (i.slice0.as_ptr(), i.slice1.as_ptr())).collect();
        let cell = noise.interp.cell_caches[noise.full_cache].values.as_ptr();
        noise.initialize_for_first_cell_x();
        for x in 0..4 {
            noise.advance_cell_x(x);
            for y in 0..48 {
                noise.select_cell_yz(y, 2);
                assert_eq!(noise.interp.cell_caches[noise.full_cache].values.as_ptr(), cell);
            }
        }
        assert!(!slices.is_empty());
        for (i, (before0, before1)) in noise.interp.interpolators.iter().zip(slices) {
            assert_eq!((i.slice0.as_ptr(), i.slice1.as_ptr()), (before0, before1));
        }
        noise.stop_interpolation();

        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
        let gradient = |axis| serde_json::json!({"type": "minecraft:gradient", "axis": axis,
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let root = compiler.compile_value(&serde_json::json!({
            "type": "minecraft:cache", "input": {
                "type": "minecraft:add", "left": gradient("x"), "right": {
                    "type": "minecraft:add", "left": gradient("z"), "right": gradient("y")
                }
            }
        }));
        let f = wrap_df(&mut noise.interp, compiler.finish(root), 0);
        let WrapKind::CacheOnce(c) = f.wraps[root as usize] else { panic!("3D cache") };
        let mut out = [0.0; 49];
        let mut before = None;
        for x in [-16, -12, -8] {
            noise.interp.cell_start_block_x = x;
            noise.interp.cell_start_block_z = 0;
            noise.interp.in_cell_x = 0;
            noise.interp.in_cell_z = 0;
            noise.interp.array_interpolation_counter += 1;
            fill_wrapped(&mut noise.interp, &f.df, &f.wraps, root, &mut out);
            for (i, v) in out.iter().enumerate() {
                let ctx = FunctionContext::new(x, -64 + i as i32 * 8, 0);
                assert_eq!(v.to_bits(), f.df.compute(ctx).to_bits());
            }
            let pool = &noise.interp.add_scratch;
            assert!(pool.len() >= 2, "both live RHS buffers must return to the pool");
            let reuse = (
                pool[pool.len() - 1].as_ptr(),
                pool[pool.len() - 2].as_ptr(),
                noise.interp.cache_once[c as usize].last_array.as_ptr(),
            );
            // The two scratch entries may swap their stack positions as nested fills return.
            let mut rhs = [reuse.0, reuse.1];
            rhs.sort_unstable();
            assert_eq!(*before.get_or_insert((rhs, reuse.2)), (rhs, reuse.2));
        }
    }

    #[test]
    fn buffered_interpolation_preserves_every_cell_value_bit() {
        // Compare the source-shaped fill against the old random-access
        // accumulation, including signed zero and large cancellation.
        for (width, height) in [(4, 8), (8, 4), (4, 12)] {
            for corners in [
                [0.0, -0.0, -0.0, 0.0, 0.0, -0.0, 0.0, -0.0],
                [1.0, -1.0, 0.1, -0.1, 1.0e10, -1.0e10, 0.3, -0.3],
                [0.1234567, -0.7654321, 0.3456789, 0.9876543, -0.5555555, 0.1111111, 0.7777777, -0.9999999],
            ] {
                let mut ip = NoiseInterpolator {
                    fn_i: 0, inner: 0, slice0: Vec::new(), slice1: Vec::new(),
                    noise000: corners[0], noise001: corners[1],
                    noise100: corners[2], noise101: corners[3],
                    noise010: corners[4], noise011: corners[5],
                    noise110: corners[6], noise111: corners[7],
                    cell_values: vec![0.0; (width * width * height) as usize],
                };
                fill_interpolated_cell(&mut ip, width, height);
                for y in 0..height {
                    for x in 0..width {
                        for z in 0..width {
                            let expected = fill_cell_value(&ip, x, y, z, 1.0 / width as f32, 1.0 / height as f32);
                            let index = (((height - 1 - y) * width + x) * width + z) as usize;
                            assert_eq!(ip.cell_values[index].to_bits(), expected.to_bits(), "{width}/{height} {x}/{y}/{z}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn noise_uniform_y_columns_match_fresh_point_bits() {
        for seed in [0, 332303982] {
            let rs = RandomState::create("minecraft:overworld", seed);
            let mut noise = NoiseChunk::new(
                &rs, -1, 0, -64, 384, 4, 8, false,
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            for field in ["temperature", "vegetation", "continents", "erosion", "ridges"] {
                let df = rs.router_field(field).clone();
                let wrapped = wrap_df(&mut noise.interp, df.clone(), 0);
                assert!(matches!(wrapped.wraps[wrapped.root as usize], WrapKind::UniformY(_)));
                for (x, z) in [(-16, 0), (0, 16), (-16, 0), (12, -4)] {
                    noise.interp.cell_start_block_x = x;
                    noise.interp.cell_start_block_z = z;
                    noise.interp.in_cell_x = 0;
                    noise.interp.in_cell_z = 0;
                    let mut values = [0.0; 49];
                    fill_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, &mut values);
                    for (index, value) in values.into_iter().enumerate() {
                        let ctx = FunctionContext::new(x, -64 + index as i32 * 8, z);
                        assert_eq!(value.to_bits(), df.compute(ctx).to_bits(), "{field} @{seed} {ctx:?}");
                        assert_eq!(eval_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, ctx).to_bits(),
                            value.to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn uniform_y_slice_does_not_reuse_an_unsliced_cache_point() {
        let rs = RandomState::create("minecraft:overworld", 0);
        let mut noise = NoiseChunk::new(
            &rs, -1, 0, -64, 384, 4, 8, false,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let empty = FxHashMap::default();
        let noises = FxHashMap::default();
        let mut compiler = crate::density::Compiler::new(&empty, &noises, 0, false, rs.positional);
        let root = compiler.compile_value(&serde_json::json!({
            "type": "minecraft:slice", "axis": "y", "coordinate": 17,
            "input": {"type": "minecraft:cache", "input": {
                "type": "minecraft:add",
                "left": {"type": "minecraft:gradient", "axis": "x",
                    "from_coordinate": -64, "to_coordinate": 64, "from_value": -1.0, "to_value": 1.0},
                "right": {"type": "minecraft:gradient", "axis": "y",
                    "from_coordinate": -64, "to_coordinate": 64, "from_value": -1.0, "to_value": 1.0}
            }}
        }));
        let df = compiler.finish(root);
        let wrapped = wrap_df(&mut noise.interp, df.clone(), 0);
        // Leave a valid but unsliced Y-array in the legacy cache first.
        // Sampling the Y=17 slice must not read its last array index.
        for (index, wrap) in wrapped.wraps.iter().enumerate() {
            if matches!(wrap, WrapKind::CacheOnce(_)) {
                let mut column = [0.0; 49];
                fill_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, index as u32, &mut column);
            }
        }
        for x in [-16, 0, 12, -16] {
            let ctx = FunctionContext::new(x, 80, 4);
            assert_eq!(eval_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, ctx).to_bits(),
                df.compute(ctx).to_bits());
        }
    }

    #[test]
    fn cell_fill_matches_point_walk_bits() {
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let make = || {
            NoiseChunk::new(
                &rs, -1, 0, -64, 384, 4, 8, false,
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            )
        };
        let mut fast = make();
        let mut walk = make();
        assert!(fast.interp.cell_caches[fast.full_cache].fillable);
        walk.interp.cell_caches[walk.full_cache].fillable = false;
        fast.initialize_for_first_cell_x();
        walk.initialize_for_first_cell_x();
        for x in 0..4 {
            fast.advance_cell_x(x);
            walk.advance_cell_x(x);
            for z in 0..4 {
                for y in 0..48 {
                    fast.select_cell_yz(y, z);
                    walk.select_cell_yz(y, z);
                    let a = &fast.interp.cell_caches[fast.full_cache].values;
                    let b = &walk.interp.cell_caches[walk.full_cache].values;
                    assert!(
                        a.iter().zip(b).all(|(p, q)| p.to_bits() == q.to_bits()),
                        "cell ({x}, {y}, {z}) differs"
                    );
                }
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn overworld_aot_matches_dynamic_interpreter_bit_for_bit() {
        for seed in [332303982i64, 20261127, -123456789] {
            let rs = RandomState::create("minecraft:overworld", seed);
            for (cx, cz) in [(0, 0), (-7, 13), (21, -9)] {
                let mut aot = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
                );
                let mut dyn_nc = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
                );
                assert!(aot.aot_overworld.is_some());
                dyn_nc.aot_overworld = None;
                // Disable `FG2` corner pruning on `dyn_nc` so raw `slice0`/`slice1` buffers
                // of all 5 interpolators are populated at every corner for direct bit comparison.
                dyn_nc.range_guard = None;

                // Preliminary surface level parity across quart grid
                for z in (cz * 16 - 16..=cz * 16 + 32).step_by(4) {
                    for x in (cx * 16 - 16..=cx * 16 + 32).step_by(4) {
                        assert_eq!(
                            aot.preliminary_surface_level(x, z),
                            dyn_nc.preliminary_surface_level(x, z),
                            "prelim mismatch seed={seed} ({x},{z})"
                        );
                    }
                }

                // Full slice + cell parity across all 4x4x48 cells
                aot.initialize_for_first_cell_x();
                dyn_nc.initialize_for_first_cell_x();
                for x in 0..4 {
                    aot.advance_cell_x(x);
                    dyn_nc.advance_cell_x(x);
                    for i in 0..5 {
                        assert_eq!(
                            aot.interp.interpolators[i].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            dyn_nc.interp.interpolators[i].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            "slice0 mismatch seed={seed} chunk=({cx},{cz}) x={x} interp={i}"
                        );
                        assert_eq!(
                            aot.interp.interpolators[i].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            dyn_nc.interp.interpolators[i].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            "slice1 mismatch seed={seed} chunk=({cx},{cz}) x={x} interp={i}"
                        );
                    }
                    for z in 0..4 {
                        for y in 0..48 {
                            aot.select_cell_yz(y, z);
                            dyn_nc.select_cell_yz(y, z);
                            let av = &aot.interp.cell_caches[aot.full_cache].values;
                            let dv = &dyn_nc.interp.cell_caches[dyn_nc.full_cache].values;
                            for k in 0..av.len() {
                                assert_eq!(
                                    av[k].to_bits(),
                                    dv[k].to_bits(),
                                    "cell mismatch seed={seed} chunk=({cx},{cz}) cell=({x},{y},{z}) k={k}: aot={} dyn={}",
                                    av[k], dv[k]
                                );
                            }
                        }
                    }
                    aot.swap_slices();
                    dyn_nc.swap_slices();
                }
                aot.stop_interpolation();
                dyn_nc.stop_interpolation();
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn overworld_aot_for_fill_matches_dynamic_interpreter_bit_for_bit() {
        use crate::chunk::ProtoChunkSections;
        use crate::structure::beardifier::{Beardifier, Rigid};
        use crate::structure::bounding_box::BoundingBox;
        use crate::structure::TerrainAdjustment;

        for seed in [332303982i64, 20260930, -123456789] {
            let rs = RandomState::create("minecraft:overworld", seed);
            let settings = crate::chunk::NoiseGeneratorSettings::from_json(rs.settings_json());
            let stone = settings.default_block;
            let water = settings.default_fluid;
            for (cx, cz, with_beard) in [(0, 0, false), (-7, 13, false), (21, -9, true), (-14, -14, true)] {
                let beard = with_beard.then(|| {
                    let b = BoundingBox::new(cx * 16 + 2, 48, cz * 16 + 2, cx * 16 + 13, 88, cz * 16 + 13);
                    std::sync::Arc::new(Beardifier::from_parts(
                        vec![Rigid {
                            box_: b,
                            terrain_adjustment: TerrainAdjustment::BeardThin,
                            ground_level_delta: 0,
                        }],
                        Vec::new(),
                        Some(b.inflated_by(12)),
                    ))
                });
                let mut aot_nc = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, water), stone, beard.clone(),
                );
                let mut dyn_nc = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, water), stone, beard,
                );
                assert!(aot_nc.aot_overworld.is_some());
                dyn_nc.aot_overworld = None;

                let mut aot_chunk = ProtoChunkSections::new(-64, 384, cx, cz);
                let mut dyn_chunk = ProtoChunkSections::new(-64, 384, cx, cz);
                crate::chunk::fill_into(&mut aot_nc, &settings, &mut aot_chunk);
                crate::chunk::fill_into(&mut dyn_nc, &settings, &mut dyn_chunk);

                assert_eq!(
                    aot_chunk.world_surface_wg, dyn_chunk.world_surface_wg,
                    "world_surface_wg mismatch seed={seed} chunk=({cx},{cz}) beard={with_beard}"
                );
                assert_eq!(
                    aot_chunk.ocean_floor_wg, dyn_chunk.ocean_floor_wg,
                    "ocean_floor_wg mismatch seed={seed} chunk=({cx},{cz}) beard={with_beard}"
                );
                assert_eq!(
                    aot_chunk.post_processing, dyn_chunk.post_processing,
                    "post_processing mismatch seed={seed} chunk=({cx},{cz}) beard={with_beard}"
                );
                for s in 0..aot_chunk.section_count() {
                    assert_eq!(
                        aot_chunk.section(s),
                        dyn_chunk.section(s),
                        "section {s} mismatch seed={seed} chunk=({cx},{cz}) beard={with_beard}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn nether_aot_matches_dynamic_interpreter_bit_for_bit() {
        use crate::structure::beardifier::{Beardifier, Rigid};
        use crate::structure::bounding_box::BoundingBox;
        use crate::structure::TerrainAdjustment;

        for seed in [332303982i64, 20261127, -123456789] {
            let rs = RandomState::create("minecraft:nether", seed);
            for (cx, cz, with_beard) in [(0, 0, false), (-7, 13, false), (21, -9, true)] {
                let beard = with_beard.then(|| {
                    let b = BoundingBox::new(cx * 16 + 2, 48, cz * 16 + 2, cx * 16 + 13, 64, cz * 16 + 13);
                    std::sync::Arc::new(Beardifier::from_parts(
                        vec![Rigid {
                            box_: b,
                            terrain_adjustment: TerrainAdjustment::BeardThin,
                            ground_level_delta: 0,
                        }],
                        Vec::new(),
                        Some(b.inflated_by(12)),
                    ))
                });
                let mut aot = NoiseChunk::new(
                    &rs, cx, cz, 0, 128, 4, 8, false,
                    FluidPicker::new(32, BlockState::AIR), BlockState::AIR, beard.clone(),
                );
                let mut dyn_nc = NoiseChunk::new(
                    &rs, cx, cz, 0, 128, 4, 8, false,
                    FluidPicker::new(32, BlockState::AIR), BlockState::AIR, beard,
                );
                assert!(aot.aot_nether.is_some());
                assert!(aot.aot_overworld.is_none());
                dyn_nc.aot_nether = None;

                aot.initialize_for_first_cell_x();
                dyn_nc.initialize_for_first_cell_x();
                for x in 0..4 {
                    aot.advance_cell_x(x);
                    dyn_nc.advance_cell_x(x);
                    assert_eq!(
                        aot.interp.interpolators[0].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        dyn_nc.interp.interpolators[0].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "nether slice0 mismatch seed={seed} chunk=({cx},{cz}) x={x}"
                    );
                    assert_eq!(
                        aot.interp.interpolators[0].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        dyn_nc.interp.interpolators[0].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "nether slice1 mismatch seed={seed} chunk=({cx},{cz}) x={x}"
                    );
                    for z in 0..4 {
                        for y in 0..16 {
                            aot.select_cell_yz(y, z);
                            dyn_nc.select_cell_yz(y, z);
                            let av = &aot.interp.cell_caches[aot.full_cache].values;
                            let dv = &dyn_nc.interp.cell_caches[dyn_nc.full_cache].values;
                            for k in 0..av.len() {
                                assert_eq!(
                                    av[k].to_bits(),
                                    dv[k].to_bits(),
                                    "nether cell mismatch seed={seed} chunk=({cx},{cz}) cell=({x},{y},{z}) k={k}: aot={} dyn={}",
                                    av[k], dv[k]
                                );
                            }
                        }
                    }
                    aot.swap_slices();
                    dyn_nc.swap_slices();
                }
                aot.stop_interpolation();
                dyn_nc.stop_interpolation();
            }
        }
    }

    #[test]
    fn wave_ef_masked_range_guard_and_2d_prepass_match_baseline_bit_exact() {
        for (dim, min_y, height, cw, ch, cy_count) in [
            ("minecraft:overworld", -64, 384, 4, 8, 48),
            ("minecraft:nether", 0, 128, 4, 8, 16),
            ("minecraft:end", 0, 128, 8, 4, 32),
        ] {
            let rs = RandomState::create(dim, 332303982);
            let mut fast = NoiseChunk::new(
                &rs, 3, -5, min_y, height, cw, ch, dim == "minecraft:overworld",
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            let mut baseline = NoiseChunk::new(
                &rs, 3, -5, min_y, height, cw, ch, dim == "minecraft:overworld",
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            if dim == "minecraft:overworld" {
                assert!(
                    fast.range_guard.as_ref().is_some_and(|rg| rg.guarded_mask.count_ones() >= 3),
                    "expected runtime RangeGuardPlan to guard Overworld noodle interpolators"
                );
            }
            // Disable Wave E+F range_guard and 2D pre-pass on baseline to cross-check exact bits.
            baseline.range_guard = None;
            baseline.yinv_prepassed = true;

            fast.initialize_for_first_cell_x();
            baseline.initialize_for_first_cell_x();
            let cx_count = 16 / cw;
            for x in 0..cx_count {
                fast.advance_cell_x(x);
                baseline.advance_cell_x(x);
                for z in 0..cx_count {
                    for y in 0..cy_count {
                        fast.select_cell_yz(y, z);
                        baseline.select_cell_yz(y, z);
                        let fv = &fast.interp.cell_caches[fast.full_cache].values;
                        let bv = &baseline.interp.cell_caches[baseline.full_cache].values;
                        for k in 0..fv.len() {
                            assert_eq!(
                                fv[k].to_bits(),
                                bv[k].to_bits(),
                                "{dim} mismatch cell=({x},{y},{z}) k={k}: fast={} base={}",
                                fv[k], bv[k]
                            );
                        }
                    }
                }
                fast.swap_slices();
                baseline.swap_slices();
            }
            fast.stop_interpolation();
            baseline.stop_interpolation();
            if dim == "minecraft:overworld" {
                // Verify chunk_surface_level 4-corner prelim_cache matches raw compute_volume_with.
                for z in (-5 * 16)..(-5 * 16 + 16) {
                    for x in (3 * 16)..(3 * 16 + 16) {
                        assert_eq!(
                            fast.chunk_surface_level(x, z).to_bits(),
                            baseline.chunk_surface_level(x, z).to_bits(),
                            "chunk_surface_level mismatch at ({x},{z})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn prelim_window_matches_fresh_evals_across_negatives_repeats_and_evictions() {
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let mut noise = NoiseChunk::new(
            &rs, -2, 3, -64, 384, 4, 8, true,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let quarts: Vec<(i32, i32)> = (-40..40)
            .step_by(4)
            .flat_map(|qx| (-40..40).step_by(4).map(move |qz| (qx, qz)))
            .collect();
        assert!(quarts.len() > 16, "more quart columns than local page pins");
        let mut expected: Vec<(i64, i32)> = Vec::new();
        for &(qx, qz) in &quarts {
            noise.prelim_cache = std::sync::Arc::new(PrelimCache::new());
            noise.interp.prelim_window = PrelimLocalPages::new();
            let v = noise.preliminary_surface_level(qx, qz);
            expected.push((column_as_long(qx, qz), v));
        }
        for _ in 0..3 {
            for &(qx, qz) in quarts.iter().rev() {
                // Non-quart block coords must quantize to the same column.
                let v = noise.preliminary_surface_level(qx + 1, qz + 2);
                let exp = expected
                    .iter()
                    .find(|(k, _)| *k == column_as_long(qx, qz))
                    .unwrap()
                    .1;
                assert_eq!(v, exp, "prelim mismatch at ({qx},{qz})");
            }
        }
    }

    #[test]
    fn wave_g_synthetic_columns_match_point_bits() {
        fn assert_masked(
            interp: &mut NoiseInterp,
            f: &WrappedFn,
            x: i32,
            z: i32,
            active: &[u8],
            label: &str,
        ) {
            let mut out = vec![0.0f32; 49];
            interp.cell_start_block_x = x;
            interp.cell_start_block_z = z;
            interp.in_cell_x = 0;
            interp.in_cell_z = 0;
            interp.array_interpolation_counter += 1;
            fill_wrapped_masked(interp, &f.df, &f.wraps, f.root, active, &mut out);
            for &yi in active {
                let y = (yi as i32 + interp.cell_noise_min_y) * interp.cell_height;
                let exp = f.df.compute(FunctionContext::new(x, y, z));
                assert_eq!(out[yi as usize].to_bits(), exp.to_bits(), "{label} masked y={y}");
            }
        }
        fn assert_unmasked(
            interp: &mut NoiseInterp,
            f: &WrappedFn,
            x: i32,
            z: i32,
            len: usize,
            label: &str,
        ) {
            let mut out = vec![0.0f32; len];
            interp.cell_start_block_x = x;
            interp.cell_start_block_z = z;
            interp.in_cell_x = 0;
            interp.in_cell_z = 0;
            interp.array_interpolation_counter += 1;
            fill_identity(interp, &f.df, &f.wraps, f.root, &mut out);
            for i in 0..len {
                let y = (i as i32 + interp.cell_noise_min_y) * interp.cell_height;
                let exp = f.df.compute(FunctionContext::new(x, y, z));
                assert_eq!(out[i].to_bits(), exp.to_bits(), "{label} unmasked y={y}");
            }
        }

        let rs = RandomState::create("minecraft:overworld", 42);
        let mut noise = NoiseChunk::new(
            &rs, 0, 0, -64, 384, 4, 8, false,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let mut params = FxHashMap::default();
        params.insert(
            "minecraft:test".to_string(),
            crate::synth263::NormalNoise::parity_parameters(-3, &[1.0, 0.5]),
        );
        let named = FxHashMap::default();
        let compile = |noise: &mut NoiseChunk, v: &serde_json::Value| -> WrappedFn {
            let mut compiler =
                crate::density::Compiler::new(&named, &params, 7, false, rs.positional.clone());
            let root = compiler.compile_value(v);
            wrap_df(&mut noise.interp, compiler.finish(root), 0)
        };
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let noise3d = serde_json::json!({"type": "minecraft:noise", "noise": "minecraft:test",
            "xz_scale": 0.25, "y_scale": 0.5});
        let noise2d = serde_json::json!({"type": "minecraft:noise", "noise": "minecraft:test",
            "xz_scale": 0.25, "y_scale": 0.0});
        let full: Vec<u8> = (0..49).collect();
        let sub: &[u8] = &[0, 1, 5, 17, 48];

        // Shift / ShiftA / ShiftB. Plans off forces the dedicated Shift arms.
        for (label, expr) in [
            ("shift", serde_json::json!({"type": "minecraft:shift", "noise": "minecraft:test"})),
            (
                "shift_a",
                serde_json::json!({"type": "minecraft:add",
                    "left": {"type": "minecraft:shift_a", "noise": "minecraft:test"},
                    "right": grad_y.clone()}),
            ),
            (
                "shift_b",
                serde_json::json!({"type": "minecraft:add",
                    "left": {"type": "minecraft:shift_b", "noise": "minecraft:test"},
                    "right": grad_y.clone()}),
            ),
        ] {
            for plans_on in [true, false] {
                let f = compile(&mut noise, &expr);
                if !plans_on {
                    noise.interp.bulk_plans.clear();
                    noise.interp.bulk_plan_memo = None;
                }
                assert_masked(&mut noise.interp, &f, 8, -12, &full, label);
                assert_masked(&mut noise.interp, &f, -20, 4, sub, label);
                assert_unmasked(&mut noise.interp, &f, 8, -12, 80, label);
                assert_unmasked(&mut noise.interp, &f, -20, 4, 3, label);
            }
        }

        // Gradient leaves (both paths, plans on and off).
        for (label, expr) in [("grad_y", grad_y.clone()), ("grad_x", grad_x.clone())] {
            for plans_on in [true, false] {
                let f = compile(&mut noise, &expr);
                if !plans_on {
                    noise.interp.bulk_plans.clear();
                    noise.interp.bulk_plan_memo = None;
                }
                assert_masked(&mut noise.interp, &f, 8, -12, &full, label);
                assert_unmasked(&mut noise.interp, &f, 8, -12, 80, label);
            }
        }

        // Y-invariant noise leaf.
        for plans_on in [true, false] {
            let f = compile(&mut noise, &noise2d);
            if !plans_on {
                noise.interp.bulk_plans.clear();
                noise.interp.bulk_plan_memo = None;
            }
            assert_masked(&mut noise.interp, &f, 8, -12, &full, "noise2d");
            assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "noise2d");
        }

        // Y-constant composite under a Y-dependent parent (entry shortcut).
        let composite = serde_json::json!({"type": "minecraft:add",
            "left": {"type": "minecraft:add", "left": noise2d.clone(),
                "right": {"type": "minecraft:mul", "left": grad_x.clone(), "right": 3.0}},
            "right": grad_y.clone()});
        let f = compile(&mut noise, &composite);
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "const_y_composite");
        assert_masked(&mut noise.interp, &f, -20, 4, sub, "const_y_composite");
        assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "const_y_composite");

        // RangeChoice on a Y ramp: partial band, all-in and all-out masks.
        let rc = serde_json::json!({"type": "minecraft:range_choice", "input": grad_y.clone(),
            "min_inclusive": -10.0, "max_exclusive": 40.0,
            "when_in_range": noise3d.clone(), "when_out_of_range": -1.0});
        let f = compile(&mut noise, &rc);
        let below: Vec<u8> = (0..=5).collect();
        let inside: Vec<u8> = (7..=12).collect();
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "rc_grad_partial");
        assert_masked(&mut noise.interp, &f, 8, -12, &below, "rc_grad_all_out");
        assert_masked(&mut noise.interp, &f, 8, -12, &inside, "rc_grad_all_in");

        // RangeChoice on a scaled ramp (BinaryConst input defeats the
        // dedicated noise-column fast path, exercising generalized pruning
        // in the unmasked path, including the partial-band segment copy).
        let rc2 = serde_json::json!({"type": "minecraft:range_choice",
            "input": {"type": "minecraft:mul", "left": grad_y.clone(), "right": 2.0},
            "min_inclusive": -10.0, "max_exclusive": 40.0,
            "when_in_range": noise3d.clone(), "when_out_of_range": -1.0});
        let f = compile(&mut noise, &rc2);
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "rc_scaled_masked");
        noise.interp.cell_noise_min_y = -8;
        assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "rc_scaled_partial");
        noise.interp.cell_noise_min_y = 0;
        assert_unmasked(&mut noise.interp, &f, 8, -12, 3, "rc_scaled_all_in");
        noise.interp.cell_noise_min_y = -8;
        assert_unmasked(&mut noise.interp, &f, 8, -12, 3, "rc_scaled_all_out");
        noise.interp.cell_noise_min_y = -8;

        // IntervalSelect on a Y ramp (masked segment prune + unmasked
        // all-same-segment prune and partial generic path).
        let isel = serde_json::json!({"type": "minecraft:interval_select",
            "input": grad_y.clone(), "thresholds": [-10.0, 40.0],
            "functions": [-2.0, noise3d.clone(), 5.0]});
        let f = compile(&mut noise, &isel);
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "isel_partial");
        assert_masked(&mut noise.interp, &f, 8, -12, &below, "isel_below");
        assert_masked(&mut noise.interp, &f, 8, -12, &inside, "isel_inside");
        noise.interp.cell_noise_min_y = 0;
        assert_unmasked(&mut noise.interp, &f, 8, -12, 3, "isel_all_same");
        noise.interp.cell_noise_min_y = -8;
        assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "isel_unmasked_partial");

        // Non-monotone interior inputs through the formerly unsound
        // Binary Mul(Const, None) / Div(None, Const) arms: both endpoints
        // sit in the outer branch while interior Ys near zero cross into
        // the inner segment. Endpoint pruning must not fire; every path
        // must stay bit-identical to scalar evaluation.
        let const_dir = serde_json::json!({"type": "minecraft:add",
            "left": grad_x.clone(), "right": 2.0});
        let abs_y = serde_json::json!({"type": "minecraft:abs", "input": grad_y.clone()});
        let mul_nonmono = serde_json::json!({"type": "minecraft:mul",
            "left": const_dir.clone(), "right": abs_y.clone()});
        let div_nonmono = serde_json::json!({"type": "minecraft:div",
            "left": abs_y.clone(), "right": const_dir});
        for (label, input) in [("mul", &mul_nonmono), ("div", &div_nonmono)] {
            let rc = serde_json::json!({"type": "minecraft:range_choice",
                "input": input.clone(), "min_inclusive": -10.0, "max_exclusive": 40.0,
                "when_in_range": noise3d.clone(), "when_out_of_range": -1.0});
            let f = compile(&mut noise, &rc);
            assert_masked(&mut noise.interp, &f, 8, -12, &full, &format!("rc_nonmono_{label}"));
            assert_masked(&mut noise.interp, &f, 8, -12, &sub, &format!("rc_nonmono_{label}_sub"));
            assert_unmasked(&mut noise.interp, &f, 8, -12, 80, &format!("rc_nonmono_{label}_unmasked"));

            let isel = serde_json::json!({"type": "minecraft:interval_select",
                "input": input.clone(), "thresholds": [-10.0, 40.0],
                "functions": [-2.0, noise3d.clone(), 5.0]});
            let f = compile(&mut noise, &isel);
            assert_masked(&mut noise.interp, &f, 8, -12, &full, &format!("isel_nonmono_{label}"));
            assert_masked(&mut noise.interp, &f, 8, -12, &sub, &format!("isel_nonmono_{label}_sub"));
            assert_unmasked(&mut noise.interp, &f, 8, -12, 80, &format!("isel_nonmono_{label}_unmasked"));
        }

        // `Min`/`Max` masking an overflowing ramp times zero: the masked
        // input is `10, 0, 10` (resp. `-10, 0, -10`) over the column, so
        // both finite endpoints sit in the outer branch while interior Ys
        // near the ramp crossing are in range. Endpoint pruning must not
        // fire on either path; results stay bit-identical to scalar.
        let grad_big = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": -1.0e37, "to_value": 1.0e37});
        let zero_overflow = serde_json::json!({"type": "minecraft:mul",
            "left": {"type": "minecraft:mul",
                "left": grad_big, "right": 100.0},
            "right": 0.0});
        let min_masked = serde_json::json!({"type": "minecraft:min",
            "left": zero_overflow.clone(), "right": 10.0});
        let max_masked = serde_json::json!({"type": "minecraft:max",
            "left": zero_overflow, "right": -10.0});
        for (label, input, min, max) in [
            ("min_masked", &min_masked, 0.0, 10.0),
            ("max_masked", &max_masked, -1.0, 5.0),
        ] {
            let rc = serde_json::json!({"type": "minecraft:range_choice",
                "input": input.clone(), "min_inclusive": min, "max_exclusive": max,
                "when_in_range": noise3d.clone(), "when_out_of_range": -1.0});
            let f = compile(&mut noise, &rc);
            assert_masked(&mut noise.interp, &f, 8, -12, &full, &format!("rc_{label}"));
            assert_masked(&mut noise.interp, &f, 8, -12, &sub, &format!("rc_{label}_sub"));
            assert_unmasked(&mut noise.interp, &f, 8, -12, 80, &format!("rc_{label}_unmasked"));
        }
        let isel = serde_json::json!({"type": "minecraft:interval_select",
            "input": min_masked.clone(), "thresholds": [-5.0, 5.0],
            "functions": [-2.0, noise3d.clone(), 5.0]});
        let f = compile(&mut noise, &isel);
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "isel_min_masked");
        assert_masked(&mut noise.interp, &f, 8, -12, &sub, "isel_min_masked_sub");
        assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "isel_min_masked_unmasked");

        // The finite counterpart keeps endpoint pruning and parity.
        let min_finite = serde_json::json!({"type": "minecraft:min",
            "left": {"type": "minecraft:mul",
                "left": grad_y.clone(), "right": 2.0},
            "right": 30.0});
        let rc = serde_json::json!({"type": "minecraft:range_choice",
            "input": min_finite, "min_inclusive": -10.0, "max_exclusive": 25.0,
            "when_in_range": noise3d.clone(), "when_out_of_range": -1.0});
        let f = compile(&mut noise, &rc);
        assert_masked(&mut noise.interp, &f, 8, -12, &full, "rc_min_finite");
        assert_masked(&mut noise.interp, &f, 8, -12, &sub, "rc_min_finite_sub");
        assert_unmasked(&mut noise.interp, &f, 8, -12, 80, "rc_min_finite_unmasked");
    }


    #[test]
    fn wave_g_y_mono_mul_div_zero_nonfinite_soundness() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        // Y-constant but not a compile-time constant, so parents stay
        // `Binary` (a numeric literal would fold to `BinaryConst`).
        let const_dir = serde_json::json!({"type": "minecraft:add",
            "left": grad_x.clone(), "right": 2.0});
        let abs_y = serde_json::json!({"type": "minecraft:abs", "input": grad_y.clone()});
        let root_dir = |doc: serde_json::Value| -> YDir {
            let mut compiler =
                crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(&doc);
            let df = compiler.finish(root);
            let wraps = vec![WrapKind::Identity; df.node_count()];
            build_bulk_plan(&df, &wraps).y_mono[df.root() as usize]
        };
        assert_eq!(root_dir(abs_y.clone()), YDir::None, "abs sanity");
        // Mul(Const, None) / Mul(None, Const) must not claim monotonicity:
        // the interior near y=0 crosses branches the endpoints never reach.
        for doc in [
            serde_json::json!({"type": "minecraft:mul", "left": const_dir.clone(), "right": abs_y.clone()}),
            serde_json::json!({"type": "minecraft:mul", "left": abs_y.clone(), "right": const_dir.clone()}),
            // Div(None, Const) likewise.
            serde_json::json!({"type": "minecraft:div", "left": abs_y.clone(), "right": const_dir.clone()}),
            // Zero times a non-monotone operand: `0 * inf`/`NaN` interiors
            // stay non-constant even though finite endpoints read as 0.
            serde_json::json!({"type": "minecraft:mul", "left": abs_y.clone(), "right": 0.0}),
        ] {
            assert_eq!(root_dir(doc.clone()), YDir::None, "{doc}");
        }
        // Monotone operands keep their (possibly direction-unknown) claims.
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:mul",
                "left": const_dir.clone(), "right": grad_y.clone()})),
            YDir::Any,
            "Mul(Const, Inc)"
        );
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:div",
                "left": grad_y.clone(), "right": const_dir.clone()})),
            YDir::Any,
            "Div(Inc, Const)"
        );
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:mul",
                "left": grad_y.clone(), "right": 0.0})),
            YDir::Const,
            "zero times monotone stays constant"
        );
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:mul",
                "left": grad_y.clone(), "right": -2.0})),
            YDir::Dec,
            "negative BinaryConst mul flips"
        );
        // Neither a zero denominator nor a multiplier overflowing f32
        // may support endpoint pruning.
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:div",
                "left": grad_y.clone(), "right": 0.0})),
            YDir::None,
            "div by literal zero"
        );
        let nonfinite = serde_json::json!({"type":"minecraft:mul", "left":grad_y, "right":1e99});
        assert_eq!(root_dir(nonfinite), YDir::None, "non-finite BinaryConst");

        // `Min`/`Max` mask a NaN operand, so a non-finite descendant must
        // taint the whole subtree even when the masked endpoints are
        // finite: `0 * (100 * big_ramp)` is `NaN, 0, NaN` over Y and
        // `min(that, 10)` is `10, 0, 10` — neither is monotone/constant,
        // although endpoint probes read `10` at both ends.
        let grad_big = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": -1.0e37, "to_value": 1.0e37});
        let grad_finite = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": -64.0, "to_value": 320.0});
        let grad_x_finite = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": -1.0, "to_value": 1.0});
        let mul = |l: serde_json::Value, r: serde_json::Value| {
            serde_json::json!({"type": "minecraft:mul", "left": l, "right": r})
        };
        let overflow = mul(grad_big.clone(), serde_json::json!(100.0));
        let zero_overflow = mul(overflow.clone(), serde_json::json!(0.0));
        for (label, doc) in [
            ("overflow", overflow.clone()),
            ("zero_overflow", zero_overflow.clone()),
            (
                "min_masked_const",
                serde_json::json!({"type": "minecraft:min",
                    "left": zero_overflow.clone(), "right": 10.0}),
            ),
            (
                "max_masked_const",
                serde_json::json!({"type": "minecraft:max",
                    "left": zero_overflow.clone(), "right": -10.0}),
            ),
            (
                "min_masked_binary",
                serde_json::json!({"type": "minecraft:min",
                    "left": zero_overflow.clone(),
                    "right": {"type": "minecraft:add",
                        "left": grad_x_finite.clone(), "right": 10.0}}),
            ),
            (
                "min_masked_nonfinite_const",
                serde_json::json!({"type": "minecraft:min",
                    "left": mul(grad_big.clone(), serde_json::json!(1e99)),
                    "right": 10.0}),
            ),
            (
                "slice_y_lerp_unbounded_alpha",
                serde_json::json!({"type": "minecraft:slice", "axis": "y",
                    "coordinate": 3,
                    "input": {"type": "minecraft:lerp",
                        "alpha": overflow.clone(),
                        "first": grad_finite.clone(),
                        "second": grad_finite.clone()}}),
            ),
        ] {
            assert_eq!(root_dir(doc.clone()), YDir::None, "{label}: {doc}");
        }
        // Finite `Min`/`Max` of monotone inputs keep their claims.
        for (label, doc) in [
            (
                "min_finite",
                serde_json::json!({"type": "minecraft:min",
                    "left": mul(grad_finite.clone(), serde_json::json!(2.0)),
                    "right": 30.0}),
            ),
            (
                "max_finite",
                serde_json::json!({"type": "minecraft:max",
                    "left": mul(grad_finite.clone(), serde_json::json!(2.0)),
                    "right": -30.0}),
            ),
        ] {
            assert_eq!(root_dir(doc.clone()), YDir::Inc, "{label}: {doc}");
        }
        // A bounded-alpha lerp under a Y slice stays constant.
        assert_eq!(
            root_dir(serde_json::json!({"type": "minecraft:slice", "axis": "y",
                "coordinate": 3,
                "input": {"type": "minecraft:lerp",
                    "alpha": grad_finite.clone(),
                    "first": grad_finite.clone(),
                    "second": grad_finite}})),
            YDir::Const,
            "slice_y_lerp_bounded_alpha"
        );
    }

    #[test]
    fn wave_g_uniform_y_const_propagation_is_deps_guarded() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let mut params = FxHashMap::default();
        params.insert(
            "minecraft:test".to_string(),
            crate::synth263::NormalNoise::parity_parameters(-3, &[1.0, 0.5]),
        );
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let noise_2d = serde_json::json!({"type": "minecraft:noise", "noise": "minecraft:test",
            "xz_scale": 0.25, "y_scale": 0.0});
        let compile = |doc: &serde_json::Value| -> DensityFunction {
            let mut compiler =
                crate::density::Compiler::new(&named, &params, 7, false, rs.positional);
            let root = compiler.compile_value(doc);
            compiler.finish(root)
        };
        // Wrapping a Y-independent child must preserve the parent's
        // evaluate-once plan as well as its monotonicity.
        let cached = serde_json::json!({"type": "minecraft:add",
            "left": noise_2d.clone(), "right": grad_x.clone()});
        let df = compile(&serde_json::json!({"type": "minecraft:add",
            "left": {"type":"minecraft:cache", "input":cached.clone()}, "right":grad_x}));
        let mut wraps = vec![WrapKind::Identity; df.node_count()];
        let cache_idx = (0..df.node_count() as u32)
            .find(|&i| matches!(df.node(i), Node::Cache(_))).unwrap();
        wraps[cache_idx as usize] = WrapKind::UniformY(0);
        assert!(build_bulk_plan(&df, &wraps).const_y[df.root() as usize]);
        assert_eq!(
            build_bulk_plan(&df, &wraps).y_mono[df.root() as usize],
            YDir::Const,
            "UniformY-wrapped Y-invariant cache node"
        );

        let df = compile(&serde_json::json!({"type": "minecraft:add",
            "left": {"type": "minecraft:cache", "input": cached},
            "right": grad_y.clone()}));
        let cache_idx = (0..df.node_count() as u32)
            .find(|&i| matches!(df.node(i), Node::Cache(_)))
            .expect("cache node");
        let mut wraps = vec![WrapKind::Identity; df.node_count()];
        wraps[cache_idx as usize] = WrapKind::UniformY(0);
        assert_eq!(
            build_bulk_plan(&df, &wraps).y_mono[df.root() as usize],
            YDir::Inc,
            "parent inherits UniformY constness"
        );

        // The guard: a `UniformY` wrap on a Y-dependent node must not
        // manufacture constness — the structural direction stands.
        let df = compile(&serde_json::json!({"type": "minecraft:mul",
            "left": grad_y, "right": 2.0}));
        let mut wraps = vec![WrapKind::Identity; df.node_count()];
        wraps[df.root() as usize] = WrapKind::UniformY(0);
        assert_eq!(
            build_bulk_plan(&df, &wraps).y_mono[df.root() as usize],
            YDir::Inc,
            "UniformY on a Y-dependent node is not const"
        );
    }

    #[test]
    fn wave_g_bulk_plan_cache_reuses_across_chunks() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let make = |rs: &RandomState, cx: i32| {
            NoiseChunk::new(
                rs, cx, 0, -64, 384, 4, 8, false,
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            )
        };
        let a = make(&rs, 0);
        let mut b = make(&rs, 1);
        assert!(!a.interp.bulk_plans.is_empty());
        assert_eq!(a.interp.bulk_plans.len(), b.interp.bulk_plans.len());
        for ((_, pa), (_, pb)) in a.interp.bulk_plans.iter().zip(&b.interp.bulk_plans) {
            assert!(std::sync::Arc::ptr_eq(pa, pb), "same RandomState must share plans");
        }
        // A second RandomState owns distinct graph allocations: no sharing.
        let rs2 = RandomState::create("minecraft:overworld", 42);
        let c = make(&rs2, 0);
        for ((_, pa), (_, pc)) in a.interp.bulk_plans.iter().zip(&c.interp.bulk_plans) {
            assert!(!std::sync::Arc::ptr_eq(pa, pc), "foreign RandomState must not alias");
        }
        // Same immutable graph wrapped twice: wrap slot ids differ, the
        // category layout does not, and the plan is shared.
        let named = FxHashMap::default();
        let mut params = FxHashMap::default();
        params.insert(
            "minecraft:test".to_string(),
            crate::synth263::NormalNoise::parity_parameters(-3, &[1.0, 0.5]),
        );
        let doc = serde_json::json!({"type": "minecraft:cache",
            "input": {"type": "minecraft:add",
                "left": {"type": "minecraft:noise", "noise": "minecraft:test",
                    "xz_scale": 0.25, "y_scale": 0.0},
                "right": {"type": "minecraft:gradient", "axis": "x",
                    "from_coordinate": -64, "to_coordinate": 320,
                    "from_value": -1.0, "to_value": 1.0}}});
        let mut compiler =
            crate::density::Compiler::new(&named, &params, 7, false, rs.positional);
        let root = compiler.compile_value(&doc);
        let df = compiler.finish(root);
        let w1 = wrap_df(&mut b.interp, df.clone(), 0);
        let w2 = wrap_df(&mut b.interp, df.clone(), 0);
        assert!(
            w1.wraps.iter().zip(&w2.wraps).any(|(x, y)| x != y),
            "second wrap must assign fresh slot ids"
        );
        let n = b.interp.bulk_plans.len();
        assert!(std::sync::Arc::ptr_eq(
            &b.interp.bulk_plans[n - 2].1,
            &b.interp.bulk_plans[n - 1].1
        ));
    }
    #[test]
    fn wave_g_bulk_plan_cache_retains_only_min_v_arc() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let doc = serde_json::json!({"type": "minecraft:mul",
            "left": {"type": "minecraft:gradient", "axis": "y",
                "from_coordinate": -64, "to_coordinate": 320,
                "from_value": -64.0, "to_value": 320.0},
            "right": 2.0});
        let other_doc = serde_json::json!({"type": "minecraft:add",
            "left": {"type": "minecraft:gradient", "axis": "y",
                "from_coordinate": -64, "to_coordinate": 320,
                "from_value": -64.0, "to_value": 320.0},
            "right": 3.0});
        let compile = |doc: &serde_json::Value| -> DensityFunction {
            let mut compiler =
                crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(doc);
            compiler.finish(root)
        };
        let beardifier = std::sync::Arc::new(crate::structure::beardifier::Beardifier::empty());
        let beardifier_weak = std::sync::Arc::downgrade(&beardifier);
        let df = compile(&doc).with_beardifier(Some(beardifier));
        let min_v_weak = std::sync::Arc::downgrade(&df.min_v);
        let key = bulk_graph_key(&df);
        let cache = BulkPlanCache::new();
        let plan = cache.get_or_build(&df, &vec![WrapKind::Identity; df.node_count()]);
        drop(df);
        // The entry pins only the `min_v` allocation behind the pointer
        // key: it survives the graph, but the beardifier does not.
        assert!(
            min_v_weak.upgrade().is_some(),
            "cache entry must retain the min_v allocation"
        );
        assert!(
            beardifier_weak.upgrade().is_none(),
            "cache entry must not retain the graph's beardifier"
        );
        // While the entry lives, a different graph cannot recycle the key.
        let df2 = compile(&other_doc);
        assert_ne!(bulk_graph_key(&df2), key);
        let plan2 = cache.get_or_build(&df2, &vec![WrapKind::Identity; df2.node_count()]);
        assert!(!std::sync::Arc::ptr_eq(&plan, &plan2));
        drop(cache);
        assert!(
            min_v_weak.upgrade().is_none(),
            "dropping the cache must release the min_v allocation"
        );
    }

    #[test]
    fn wave_g_bulk_plans_match_baseline_bit_exact() {
        for (dim, min_y, height, cw, ch, cy_count) in [
            ("minecraft:overworld", -64, 384, 4, 8, 48),
            ("minecraft:nether", 0, 128, 4, 8, 16),
            ("minecraft:end", 0, 128, 8, 4, 32),
        ] {
            let rs = RandomState::create(dim, 332303982);
            let mut fast = NoiseChunk::new(
                &rs, 3, -5, min_y, height, cw, ch, dim == "minecraft:overworld",
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            let mut baseline = NoiseChunk::new(
                &rs, 3, -5, min_y, height, cw, ch, dim == "minecraft:overworld",
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            assert!(
                fast.interp.bulk_plans.iter().any(|(_, p)| p.const_y.iter().any(|&b| b)),
                "{dim}: expected some Y-constant bulk nodes"
            );
            assert!(
                fast.interp
                    .bulk_plans
                    .iter()
                    .any(|(_, p)| p.y_mono.iter().any(|&d| d != YDir::None)),
                "{dim}: expected some Y-monotone bulk nodes"
            );
            baseline.range_guard = None;
            baseline.yinv_prepassed = true;
            baseline.interp.bulk_plans.clear();
            baseline.interp.bulk_plan_memo = None;

            fast.initialize_for_first_cell_x();
            baseline.initialize_for_first_cell_x();
            let cx_count = 16 / cw;
            for x in 0..cx_count {
                fast.advance_cell_x(x);
                baseline.advance_cell_x(x);
                for z in 0..cx_count {
                    for y in 0..cy_count {
                        fast.select_cell_yz(y, z);
                        baseline.select_cell_yz(y, z);
                        let fv = &fast.interp.cell_caches[fast.full_cache].values;
                        let bv = &baseline.interp.cell_caches[baseline.full_cache].values;
                        for k in 0..fv.len() {
                            assert_eq!(
                                fv[k].to_bits(),
                                bv[k].to_bits(),
                                "{dim} mismatch cell=({x},{y},{z}) k={k}"
                            );
                        }
                    }
                }
                fast.swap_slices();
                baseline.swap_slices();
            }
            fast.stop_interpolation();
            baseline.stop_interpolation();
        }
    }

}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_chunk_slices_avx512(
    aot: &crate::random_state::OverworldAotNoises,
    bx0: i32,
    bz0: i32,
    y_start: i32,
    y_step: i32,
    ny: usize,
    sky_prune_above_y: i32,
    has_beardifier: bool,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(aot);
    worldgen_vanilla_aot::fill_overworld_chunk_slices(
        &wrapped,
        bx0,
        bz0,
        y_start,
        y_step,
        ny,
        sky_prune_above_y,
        has_beardifier,
        out0,
        out1,
        out2,
        out3,
        out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_chunk_slices_avx2(
    aot: &crate::random_state::OverworldAotNoises,
    bx0: i32,
    bz0: i32,
    y_start: i32,
    y_step: i32,
    ny: usize,
    sky_prune_above_y: i32,
    has_beardifier: bool,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(aot);
    worldgen_vanilla_aot::fill_overworld_chunk_slices(
        &wrapped,
        bx0,
        bz0,
        y_start,
        y_step,
        ny,
        sky_prune_above_y,
        has_beardifier,
        out0,
        out1,
        out2,
        out3,
        out4,
    );
}

#[cfg(feature = "vanilla-aot")]
#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_overworld_chunk_slices_dispatch(
    aot: &crate::random_state::OverworldAotNoises,
    bx0: i32,
    bz0: i32,
    y_start: i32,
    y_step: i32,
    ny: usize,
    sky_prune_above_y: i32,
    has_beardifier: bool,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe {
                fill_overworld_chunk_slices_avx512(
                    aot,
                    bx0,
                    bz0,
                    y_start,
                    y_step,
                    ny,
                    sky_prune_above_y,
                    has_beardifier,
                    out0,
                    out1,
                    out2,
                    out3,
                    out4,
                );
            }
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe {
                fill_overworld_chunk_slices_avx2(
                    aot,
                    bx0,
                    bz0,
                    y_start,
                    y_step,
                    ny,
                    sky_prune_above_y,
                    has_beardifier,
                    out0,
                    out1,
                    out2,
                    out3,
                    out4,
                );
            }
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                fill_overworld_chunk_slices_avx2(
                    aot,
                    bx0,
                    bz0,
                    y_start,
                    y_step,
                    ny,
                    sky_prune_above_y,
                    has_beardifier,
                    out0,
                    out1,
                    out2,
                    out3,
                    out4,
                );
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(aot);
        worldgen_vanilla_aot::fill_overworld_chunk_slices(
            &wrapped,
            bx0,
            bz0,
            y_start,
            y_step,
            ny,
            sky_prune_above_y,
            has_beardifier,
            out0,
            out1,
            out2,
            out3,
            out4,
        );
        return;
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::fill_overworld_chunk_slices(
        aot,
        bx0,
        bz0,
        y_start,
        y_step,
        ny,
        sky_prune_above_y,
        has_beardifier,
        out0,
        out1,
        out2,
        out3,
        out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_overworld_final_cell_squeeze_only_avx512(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_overworld_final_cell_squeeze_only(i0, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_overworld_final_cell_squeeze_only_avx2(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_overworld_final_cell_squeeze_only(i0, out);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_overworld_final_cell_squeeze_only_dispatch(i0: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_overworld_final_cell_squeeze_only_avx512(i0, out) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_overworld_final_cell_squeeze_only_avx2(i0, out) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_overworld_final_cell_squeeze_only_avx2(i0, out) };
            return;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    worldgen_vanilla_aot::fill_overworld_final_cell_squeeze_only(i0, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_final_slice_avx512(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(aot);
    worldgen_vanilla_aot::fill_overworld_final_slice(
        &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_final_slice_avx2(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(aot);
    worldgen_vanilla_aot::fill_overworld_final_slice(
        &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(feature = "vanilla-aot")]
#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_overworld_final_slice_dispatch(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe {
                fill_overworld_final_slice_avx512(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe {
                fill_overworld_final_slice_avx2(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                fill_overworld_final_slice_avx2(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(aot);
        worldgen_vanilla_aot::fill_overworld_final_slice(
            &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
        );
        return;
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::fill_overworld_final_slice(
        aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_nether_final_slice_avx512(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    let wrapped = crate::random_state::NetherAotNoisesAvx512(aot);
    worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_nether_final_slice_avx2(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    let wrapped = crate::random_state::NetherAotNoisesAvx2(aot);
    worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_nether_final_slice_dispatch(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_nether_final_slice_avx512(aot, x, z, y_start, y_step, out0) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_nether_final_slice_avx2(aot, x, z, y_start, y_step, out0) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_nether_final_slice_avx2(aot, x, z, y_start, y_step, out0) };
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::NetherAotNoisesNeon(aot);
        worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
        return;
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::fill_nether_final_slice(aot, x, z, y_start, y_step, out0);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_overworld_final_cell_no_beardifier_avx512(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_overworld_final_cell_no_beardifier_avx2(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_overworld_final_cell_no_beardifier_dispatch(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_overworld_final_cell_no_beardifier_avx512(i0, i1, i2, i3, i4, out) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_overworld_final_cell_no_beardifier_avx2(i0, i1, i2, i3, i4, out) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_overworld_final_cell_no_beardifier_avx2(i0, i1, i2, i3, i4, out) };
            return;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_nether_final_cell_no_beardifier_avx512(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_nether_final_cell_no_beardifier_avx2(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_nether_final_cell_no_beardifier_dispatch(i0: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_nether_final_cell_no_beardifier_avx512(i0, out) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_nether_final_cell_no_beardifier_avx2(i0, out) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_nether_final_cell_no_beardifier_avx2(i0, out) };
            return;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}
