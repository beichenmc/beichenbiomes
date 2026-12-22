//! The density-function AST, parser and flat `Vec<Node>` evaluator, at 26.3.
//!
//! 26.3 replaced the whole density package (`docs/26.3-upgrade-diff.md` §7):
//! `levelgen/DensityFunctions` moved to `levelgen/densityfunction/` and split
//! into `DensityFunctions` (registry + factories), `densityfunction/{generator,
//! op}/*` (one class per node) and `densityfunction/{DensitySampler,
//! DensityVolume,SamplerContext,…}` (volume/point sampling). Every node samples
//! in **`float`** (`DensitySampler.sampleValue` returns `float`,
//! `DensitySampler`); `cache_once`/`cache_2d`/`cache_all_in_cell`/
//! `flat_cache` collapsed into one `cache` node (`CacheFunction`);
//! `shifted_noise` folded into `noise` with optional `shift_x`/`shift_z`
//! (`NoiseFunction`); `y_clamped_gradient` became `gradient` with an
//! `axis` (`GradientFunction`); `end_islands` became
//! `end_outer_islands` (`EndIslandFunction`); `invert` is a `div`/`sub`
//! composition; and `argument1`/`argument2` are `left`/`right`
//! (`BinaryFunction`).
//!
//! Our evaluator keeps the flat `Vec<Node>` design: one node per JSON object,
//! children by index, side tables for instantiated noise and for the argument
//! ranges vanilla tracks on `Interval`.

use rustc_hash::FxHashMap;
use serde_json::Value;

use mc_random::RandomSource;

use crate::mth;
use crate::synth263::{BlendedNoise, FbmSet, NoiseParameters, NoiseStack, NormalNoise, SimplexNoise};

/// The point a density function is sampled at — `DensitySampler.sampleValue`'s
/// `(blockX, blockY, blockZ)`.
#[derive(Clone, Copy, Debug)]
pub struct FunctionContext {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl FunctionContext {
    pub fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
}

/// `UnaryFunction.Type` (`UnaryFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryKind {
    Abs,
    Square,
    Cube,
    Sqrt,
    HalfNegative,
    QuarterNegative,
    Reciprocal,
    Negate,
    Squeeze,
    Log,
    Sign,
}

impl UnaryKind {
    /// `UnaryFunction.LeakyReLUSampler.apply` (`UnaryFunction`).
    #[inline]
    fn leaky_relu(negative_factor: f32, input: f32) -> f32 {
        if input > 0.0 {
            input
        } else {
            input * negative_factor
        }
    }

    /// The point-sample body of each `UnaryFunction.*Sampler`.
    #[inline]
    pub fn apply(self, input: f32) -> f32 {
        match self {
            UnaryKind::Abs => input.abs(),
            UnaryKind::Square => input * input,
            // `Mth.cube` (`Mth`).
            UnaryKind::Cube => input * input * input,
            UnaryKind::Sqrt => input.sqrt(),
            UnaryKind::HalfNegative => Self::leaky_relu(0.5, input),
            UnaryKind::QuarterNegative => Self::leaky_relu(0.25, input),
            UnaryKind::Reciprocal => 1.0 / input,
            UnaryKind::Negate => -input,
            // `UnaryFunction.SqueezeSampler` (`UnaryFunction`).
            UnaryKind::Squeeze => {
                let clamped = input.clamp(-1.0, 1.0);
                clamped / 2.0 - clamped * clamped * clamped / 24.0
            }
            // `UnaryFunction.LogSampler` (`UnaryFunction`).
            UnaryKind::Log => {
                if input > 0.0 {
                    input.ln().max(0.0)
                } else {
                    0.0
                }
            }
            UnaryKind::Sign => {
                if input == 0.0 {
                    0.0
                } else if input > 0.0 {
                    1.0
                } else {
                    -1.0
                }
            }
        }
    }
}

/// `BinaryFunction.Type` (`BinaryFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryKind {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

/// `RoundFunction.Type` (`RoundFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoundKind {
    Floor,
    Round,
    Ceil,
    Truncate,
}

impl RoundKind {
    /// `RoundFunction.roundToInteger` (`RoundFunction`).
    #[inline]
    pub(crate) fn round_to_integer(self, input: f32) -> f32 {
        match self {
            RoundKind::Floor => input.floor(),
            // `Math.round(float)` rounds half up.
            RoundKind::Round => (input + 0.5).floor(),
            RoundKind::Ceil => input.ceil(),
            RoundKind::Truncate => {
                if input > 0.0 {
                    input.floor()
                } else {
                    input.ceil()
                }
            }
        }
    }
}

/// `DistanceMetric` (`DistanceMetric`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DistanceMetric {
    Euclidean,
    EuclideanSquared,
    Manhattan,
    Chebyshev,
}

impl DistanceMetric {
    fn from_name(name: &str) -> Self {
        match name {
            "euclidean" => DistanceMetric::Euclidean,
            "euclidean_squared" => DistanceMetric::EuclideanSquared,
            "manhattan" => DistanceMetric::Manhattan,
            "chebyshev" => DistanceMetric::Chebyshev,
            other => panic!("unknown distance metric {other}"),
        }
    }

    /// `DistanceMetric.compute(dx, dy, dz)` (`DistanceMetric`).
    #[inline]
    fn compute(self, dx: f32, dy: f32, dz: f32) -> f32 {
        match self {
            DistanceMetric::Euclidean => mth::sqrt_f32(dx * dx + dy * dy + dz * dz),
            DistanceMetric::EuclideanSquared => dx * dx + dy * dy + dz * dz,
            DistanceMetric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
            DistanceMetric::Chebyshev => dx.abs().max(dy.abs()).max(dz.abs()),
        }
    }
}

/// `Direction.Axis`: the axis a `gradient` or `slice` varies along.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn from_name(name: &str) -> Self {
        match name {
            "x" => Axis::X,
            "y" => Axis::Y,
            "z" => Axis::Z,
            other => panic!("unknown axis {other}"),
        }
    }

    #[inline]
    fn choose(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Axis::X => x,
            Axis::Y => y,
            Axis::Z => z,
        }
    }
}

/// `TilingMode` (`TilingMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TilingMode {
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}

/// Contiguous arena representation of `CubicSpline<SplineFunction.Coordinate>`
/// (`FG5`: eliminates hundreds of nested `Box<Spline>` + `Vec` pointer chases per
/// evaluation while preserving exact IEEE-754 binary-search and Hermite arithmetic).
#[derive(Clone, Debug)]
pub(crate) struct FlatSplineHeader {
    pub coordinate: u32,
    pub offset: u32,
    pub len: u16,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FlatSplineVal {
    Constant(f32),
    SubSpline(u32),
}

#[derive(Clone, Debug)]
pub(crate) struct FlatSpline {
    pub headers: Box<[FlatSplineHeader]>,
    pub locations: Box<[f32]>,
    pub derivatives: Box<[f32]>,
    pub values: Box<[FlatSplineVal]>,
}

impl FlatSpline {
    #[inline]
    pub(crate) fn eval(&self, get_coord: &mut (impl FnMut(u32) -> f32 + ?Sized)) -> f32 {
        self.eval_node(0, get_coord)
    }

    #[inline]
    fn eval_node(&self, hdr_idx: u32, get_coord: &mut (impl FnMut(u32) -> f32 + ?Sized)) -> f32 {
        let hdr = &self.headers[hdr_idx as usize];
        let input = get_coord(hdr.coordinate);
        let off = hdr.offset as usize;
        let len = hdr.len as usize;
        let locs = &self.locations[off..off + len];
        let ders = &self.derivatives[off..off + len];
        let vals = &self.values[off..off + len];
        let start = mth::binary_search(0, len as i32, |i| input < locs[i as usize]) - 1;
        let last = len as i32 - 1;
        if start < 0 {
            let base = match vals[0] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
            };
            let d = ders[0];
            return if d == 0.0 { base } else { base + d * (input - locs[0]) };
        }
        if start == last {
            let li = last as usize;
            let base = match vals[li] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
            };
            let d = ders[li];
            return if d == 0.0 { base } else { base + d * (input - locs[li]) };
        }
        let si = start as usize;
        let x1 = locs[si];
        let x2 = locs[si + 1];
        let t = (input - x1) / (x2 - x1);
        let y1 = match vals[si] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
        };
        let y2 = match vals[si + 1] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
        };
        let d1 = ders[si];
        let d2 = ders[si + 1];
        let a = d1 * (x2 - x1) - (y2 - y1);
        let b = -d2 * (x2 - x1) + (y2 - y1);
        mth::lerp_f32(t, y1, y2) + t * (1.0 - t) * mth::lerp_f32(t, a, b)
    }

    /// Evaluate directly against a precomputed table of node values (zero closure overhead).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn eval_from_slice(&self, node_vals: &[f32]) -> f32 {
        self.eval_node_from_slice(0, node_vals)
    }

    #[inline]
    fn eval_node_from_slice(&self, hdr_idx: u32, node_vals: &[f32]) -> f32 {
        let hdr = &self.headers[hdr_idx as usize];
        let input = node_vals[hdr.coordinate as usize];
        let off = hdr.offset as usize;
        let len = hdr.len as usize;
        let locs = &self.locations[off..off + len];
        let ders = &self.derivatives[off..off + len];
        let vals = &self.values[off..off + len];
        let start = mth::binary_search(0, len as i32, |i| input < locs[i as usize]) - 1;
        let last = len as i32 - 1;
        if start < 0 {
            let base = match vals[0] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
            };
            let d = ders[0];
            return if d == 0.0 { base } else { base + d * (input - locs[0]) };
        }
        if start == last {
            let li = last as usize;
            let base = match vals[li] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
            };
            let d = ders[li];
            return if d == 0.0 { base } else { base + d * (input - locs[li]) };
        }
        let si = start as usize;
        let x1 = locs[si];
        let x2 = locs[si + 1];
        let t = (input - x1) / (x2 - x1);
        let y1 = match vals[si] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
        };
        let y2 = match vals[si + 1] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
        };
        let d1 = ders[si];
        let d2 = ders[si + 1];
        let a = d1 * (x2 - x1) - (y2 - y1);
        let b = -d2 * (x2 - x1) + (y2 - y1);
        mth::lerp_f32(t, y1, y2) + t * (1.0 - t) * mth::lerp_f32(t, a, b)
    }

}

/// One AST node.
#[derive(Clone, Debug)]
pub(crate) enum Node {
    /// `ConstantFunction` (`ConstantFunction`).
    Constant(f32),
    /// `UnaryFunction` (`UnaryFunction`).
    Unary(UnaryKind, u32),
    /// `BinaryFunction` (`BinaryFunction`).
    Binary(BinaryKind, u32, u32),
    /// The constant folds `BinaryFunction.compileSampler` produces
    /// (`BinaryFunction`): `value_is_left` says which side `c` was.
    BinaryConst(BinaryKind, u32, f32, bool),
    /// `ClampFunction` (`ClampFunction`).
    Clamp { input: u32, min: f32, max: f32 },
    /// `RoundFunction` (`RoundFunction`).
    Round {
        kind: RoundKind,
        input: u32,
        multiple: u32,
    },
    /// `PowFunction` (`PowFunction`).
    Pow { base: u32, exponent: u32 },
    /// `LerpFunction` (`LerpFunction`).
    Lerp {
        alpha: u32,
        first: u32,
        second: u32,
    },
    /// `GradientFunction` (`GradientFunction`).
    Gradient {
        axis: Axis,
        tiling: TilingMode,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: f32,
        to_value: f32,
    },
    /// `SliceFunction` (`SliceFunction`).
    Slice {
        axis: Axis,
        coordinate: i32,
        input: u32,
    },
    /// `NoiseFunction` (`NoiseFunction`); a `zero` shift compiles away
    /// (`NoiseFunction`).
    Noise {
        noise: u32,
        xz_scale: f64,
        y_scale: f64,
        shift_x: Option<u32>,
        shift_z: Option<u32>,
    },
    /// `ShiftNoiseFunction.Shift` / `.ShiftA` / `.ShiftB`
    /// (`ShiftNoiseFunction`).
    Shift { kind: ShiftKind, noise: u32 },
    /// `SimpleDensityFunction.BLEND_ALPHA` (`SimpleDensityFunction`).
    BlendAlpha,
    /// `SimpleDensityFunction.BLEND_OFFSET` (`SimpleDensityFunction`).
    BlendOffset,
    /// `SimpleDensityFunction.BEARDIFIER` (`SimpleDensityFunction`).
    Beardifier,
    /// `BlendDensityFunction` (`BlendDensityFunction`).
    BlendDensity(u32),
    /// `RangeChoiceFunction` (`RangeChoiceFunction`).
    RangeChoice {
        input: u32,
        min_inclusive: f32,
        max_exclusive: f32,
        when_in_range: u32,
        when_out_of_range: u32,
    },
    /// `IntervalSelectFunction` (`IntervalSelectFunction`).
    IntervalSelect {
        input: u32,
        thresholds: Vec<f32>,
        functions: Vec<u32>,
    },
    /// `SplineFunction` (`SplineFunction`).
    Spline(FlatSpline),
    /// `CacheFunction` (`CacheFunction`): a pass-through here; the
    /// marker survives for `NoiseChunk`'s cache assignment.
    Cache(u32),
    /// `InterpolatedFunction` (`InterpolatedFunction`).
    Interpolated {
        input: u32,
        cell_size_xz: i32,
        cell_size_y: i32,
    },
    /// `FindTopSurfaceFunction` (`FindTopSurfaceFunction`).
    FindTopSurface {
        density: u32,
        upper_bound: u32,
        lower_bound: i32,
        cell_height: i32,
    },
    /// `BlendedNoise` used as `old_blended_noise` (`BlendedNoise`).
    OldBlendedNoise(u32),
    /// `EndIslandFunction` (`EndIslandFunction`).
    EndIsland(u32),
    /// `DistanceToPointFunction` (`DistanceToPointFunction`).
    DistanceToPoint {
        x: i32,
        y: i32,
        z: i32,
        metric: DistanceMetric,
    },
}

/// `ShiftNoiseFunction` variants (`ShiftNoiseFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShiftKind {
    Shift,
    ShiftA,
    ShiftB,
}

/// Compiled density function. The node and side tables are `Arc`-shared, so a
/// clone (one per `NoiseChunk` field) copies no table data.
#[derive(Clone, Debug)]
pub struct DensityFunction {
    nodes: std::sync::Arc<[Node]>,
    root: u32,
    noises: std::sync::Arc<[NoiseStack]>,
    blended: std::sync::Arc<[(BlendedNoise, FbmSet)]>,
    islands: std::sync::Arc<[SimplexNoise]>,
    /// Per-node argument range (`Interval.min`/`max`), used by `Min`/`Max`
    /// short-circuits and by the callers that bound a field.
    pub(crate) min_v: std::sync::Arc<[f32]>,
    pub(crate) max_v: std::sync::Arc<[f32]>,
    /// Per-node conservative may-produce-NaN flags from compile-time analysis
    /// (`Compiler::node_may_nan`). Finite bounds alone do not exclude NaN, so
    /// structural monotonicity consumers (`NoiseChunk` bulk plans, the point
    /// sampler's positive-Y band) read this alongside `min_v`/`max_v`.
    pub(crate) may_nan: std::sync::Arc<[bool]>,
    /// Precomputed per-node axis-dependency bitmask (`DEP_X`/`DEP_Y`/`DEP_Z`), computed
    /// once at compile time in O(N) during `Compiler::push`. Y-invariance for a node is
    /// `deps[idx] & DEP_Y == 0`, exposed as `is_y_invariant_node`.
    deps: std::sync::Arc<[u8]>,
    /// Compile-time graph-reduction counters (dead-branch pruning, spline trimming).
    reduction_stats: GraphReductionStats,
    /// The chunk's `Beardifier` (`Beardifier.CONTEXT_KEY`); `None` is
    /// `Beardifier.EMPTY` (0).
    beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    /// Optional AOT ore-vein fast path for vanilla 26.3 Overworld.
    #[cfg(feature = "vanilla-aot")]
    aot_ore_vein: Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)>,
}

/// Counters for compile-time graph reduction (interval-driven dead-branch pruning and
/// spline optimization), recorded during `Compiler::push` and exposed on the finished
/// [`DensityFunction`] via [`DensityFunction::graph_reduction_stats`] for benchmarks and
/// tests. Every counter counts *prune decisions* at compile time; a pruned node is never
/// emitted, so parents reference the surviving child directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphReductionStats {
    /// `range_choice` nodes replaced by their `when_in_range` branch (input provably
    /// always in `[min_inclusive, max_exclusive)` and provably never NaN).
    pub range_choice_to_in_range: u32,
    /// `range_choice` nodes replaced by their `when_out_of_range` branch (input provably
    /// always outside the range, or the range is empty / NaN-bounded so the predicate is
    /// always false — NaN inputs also land here, matching evaluation).
    pub range_choice_to_out_of_range: u32,
    /// `interval_select` nodes replaced by their single provably-selected function.
    pub interval_select_to_function: u32,
    /// Individual thresholds (and their leading/trailing functions) dropped from
    /// `interval_select` nodes whose unreachable selection regions were trimmed.
    pub interval_select_thresholds_dropped: u32,
    /// `clamp` nodes replaced by their input (input bounds already inside `[min, max]`;
    /// bit-exact also for NaN inputs, which `clamp` passes through).
    pub clamp_identity: u32,
    /// `clamp` nodes replaced by the constant `min` (input provably never above `min`).
    pub clamp_to_min: u32,
    /// `clamp` nodes replaced by the constant `max` (input provably never below `max`).
    pub clamp_to_max: u32,
    /// `min`/`max` nodes replaced by the operand that provably always wins (strict
    /// interval separation, winner provably never NaN).
    pub min_max_pruned: u32,
    /// `spline` nodes folded to a constant (every reachable value is the same finite
    /// non-zero constant with all-zero derivatives, or a single zero-derivative point).
    pub spline_constant_folded: u32,
    /// Spline points dropped because the coordinate's bounds prove their segments
    /// unreachable (summed over all headers of trimmed splines).
    pub spline_points_dropped: u32,
    /// Total prune decisions (one per replaced/trimmed node; `interval_select` trimming
    /// counts once here plus its dropped thresholds above).
    pub total_pruned: u32,
}

/// Axis-dependency bitmask bits stored per node (see the `deps` table on `DensityFunction`).
const DEP_X: u8 = 1;
const DEP_Y: u8 = 1 << 1;
const DEP_Z: u8 = 1 << 2;
const DEP_ALL: u8 = DEP_X | DEP_Y | DEP_Z;

#[inline]
fn axis_bit(axis: Axis) -> u8 {
    match axis {
        Axis::X => DEP_X,
        Axis::Y => DEP_Y,
        Axis::Z => DEP_Z,
    }
}

/// Sanitize a computed `(lo, hi)` interval into a conservative bound: NaN endpoints or an
/// inverted interval (both produced by NaN corner arithmetic in the interval helpers)
/// widen to the full range. Stored per-node bounds are always sanitized *and* widened by
/// a few ulps (see `widen_bounds`) before any pruning decision reads them, so an unsound
/// endpoint can never justify removing a branch.
#[inline]
fn sanitize_bounds(lo: f32, hi: f32) -> (f32, f32) {
    if lo.is_nan() || hi.is_nan() || lo > hi {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else {
        (lo, hi)
    }
}

#[inline]
fn next_up_f32(v: f32) -> f32 {
    if v == f32::INFINITY {
        v
    } else if v == 0.0 {
        f32::from_bits(1)
    } else if v > 0.0 {
        f32::from_bits(v.to_bits() + 1)
    } else {
        f32::from_bits(v.to_bits() - 1)
    }
}

#[inline]
fn next_down_f32(v: f32) -> f32 {
    if v == f32::NEG_INFINITY {
        v
    } else if v == 0.0 {
        -f32::from_bits(1)
    } else if v > 0.0 {
        f32::from_bits(v.to_bits() - 1)
    } else {
        f32::from_bits(v.to_bits() + 1)
    }
}

/// Widen a sanitized interval outward by a few ulps per side, covering the rounding of
/// the endpoint arithmetic that produced it (products, divisions, `powf`, …). Applied to
/// every stored node bound at compile time; compounding over depth stays far below any
/// pruning margin in practice and only ever *disables* a prune.
#[inline]
fn widen_bounds(lo: f32, hi: f32) -> (f32, f32) {
    let (mut lo, mut hi) = (lo, hi);
    for _ in 0..4 {
        lo = next_down_f32(lo);
        hi = next_up_f32(hi);
    }
    (lo, hi)
}

/// Whether a `(lo, hi, may_be_nan)` interval can hold a non-finite value.
#[inline]
fn desc_unbounded(b: (f32, f32, bool)) -> bool {
    b.0 == f32::NEG_INFINITY || b.1 == f32::INFINITY
}

/// Which side of a `min`/`max` always wins, if either provably does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MinMaxWinner {
    Left,
    Right,
}

/// Sound `min`/`max` pruning for one pair of operands given `(lo, hi, may_be_nan)` bounds.
/// A winner must *strictly* separate from the loser (`<`/`>`), which avoids every
/// signed-zero equality hazard, and the winner must provably never be NaN (Rust
/// `f32::min`/`max` swallow a NaN *loser*, returning the winner, but a NaN winner would be
/// replaced by the loser). A NaN loser is fine.
fn minmax_winner(kind: BinaryKind, left: (f32, f32, bool), right: (f32, f32, bool)) -> Option<MinMaxWinner> {
    match kind {
        BinaryKind::Min => {
            if !left.2 && left.1 < right.0 {
                Some(MinMaxWinner::Left)
            } else if !right.2 && right.1 < left.0 {
                Some(MinMaxWinner::Right)
            } else {
                None
            }
        }
        BinaryKind::Max => {
            if !left.2 && left.0 > right.1 {
                Some(MinMaxWinner::Left)
            } else if !right.2 && right.0 > left.1 {
                Some(MinMaxWinner::Right)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// What a `clamp` node can be replaced by, given its input bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ClampPrune {
    Identity,
    ToMin(f32),
    ToMax(f32),
}

/// Sound `clamp` pruning. Identity (`clamp(v) == v` for every `v`, including NaN which
/// `clamp_f32` passes through untouched) needs the input interval inside `[min, max]`.
/// Constant folds additionally need the input provably never NaN (a NaN would pass through
/// `clamp`, not become the bound), `min <= max`, and a signed-zero guard: when the bound is
/// `±0` and the input interval contains zero, `clamp` can return the input's zero sign
/// rather than the bound's, so folding to the bound would change bits.
fn clamp_prune(lo: f32, hi: f32, may_nan: bool, min: f32, max: f32) -> Option<ClampPrune> {
    if lo.is_nan() || hi.is_nan() || lo > hi {
        return None;
    }
    if lo >= min && hi <= max {
        return Some(ClampPrune::Identity);
    }
    if may_nan {
        return None;
    }
    let zero_ambiguous = lo <= 0.0 && hi >= 0.0;
    // `hi == min` needs `min <= max` (otherwise `v == min` falls through to `max`);
    // strict `hi < min` always takes the `min` branch regardless of `max`.
    if hi <= min && !(min == 0.0 && zero_ambiguous) && (min <= max || hi < min) {
        return Some(ClampPrune::ToMin(min));
    }
    // Symmetrically for `max`: the input must also never take the `min` branch
    // (`lo >= min`), and strict `lo > max` always takes the `max` branch.
    if lo >= max && lo >= min && !(max == 0.0 && zero_ambiguous) && (min <= max || lo > max) {
        return Some(ClampPrune::ToMax(max));
    }
    None
}

/// Which branch of a `range_choice` is provably always taken, if either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RangeBranch {
    InRange,
    OutOfRange,
}

/// Sound `range_choice` pruning. Evaluation is `v >= min && v < max`; NaN takes the
/// out-of-range branch. Hence out-of-range is provable from ordered separation alone
/// (`hi < min` strict — `hi == min` admits `v == min`, which is in range; or `lo >= max` —
/// `lo == max` admits only out-of-range values), while in-range additionally requires the
/// input provably never NaN. An empty range (`!(min < max)`, including NaN bounds) makes
/// the predicate always false, NaN input included.
fn range_choice_branch(lo: f32, hi: f32, may_nan: bool, min_inclusive: f32, max_exclusive: f32) -> Option<RangeBranch> {
    if !(min_inclusive < max_exclusive) {
        return Some(RangeBranch::OutOfRange);
    }
    if hi < min_inclusive || lo >= max_exclusive {
        return Some(RangeBranch::OutOfRange);
    }
    if !may_nan && lo >= min_inclusive && hi < max_exclusive {
        return Some(RangeBranch::InRange);
    }
    None
}

/// Inclusive range of `interval_select` function indices that can still be selected given
/// the input bounds, assuming ascending thresholds and `functions.len() == thresholds.len() + 1`
/// (callers check both; the helper itself also bails to keep-everything on a NaN
/// threshold or a non-ascending pair, so a singleton `[NaN]` threshold — where the
/// caller's `windows` check is vacuous — cannot fold to the wrong function).
/// Function `i` is selected iff `thresholds[i-1] <= v < thresholds[i]`
/// (with the ends open); NaN selects the last function, so a may-NaN input never trims the
/// tail. The result is a superset of the truly reachable indices (bounds are widened), and
/// `(0, thresholds.len())` — keep everything — for any degenerate input.
fn interval_select_kept_range(lo: f32, hi: f32, may_nan: bool, thresholds: &[f32]) -> (usize, usize) {
    let last_fn = thresholds.len();
    if lo.is_nan()
        || hi.is_nan()
        || lo > hi
        || thresholds.iter().any(|t| t.is_nan())
        || thresholds.windows(2).any(|w| w[0] > w[1])
    {
        return (0, last_fn);
    }
    let first = thresholds.iter().filter(|&&t| t <= lo).count();
    let last = if may_nan {
        last_fn
    } else {
        thresholds.iter().filter(|&&t| t <= hi).count()
    };
    if first > last {
        (0, last_fn)
    } else {
        (first, last)
    }
}

impl DensityFunction {
    pub fn beardifier(&self) -> Option<&crate::structure::beardifier::Beardifier> {
        self.beardifier.as_deref()
    }

    #[must_use]
    pub fn with_beardifier(
        mut self,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        self.beardifier = beardifier;
        self
    }

    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn with_aot_ore_vein(
        mut self,
        aot: Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)>,
    ) -> Self {
        self.aot_ore_vein = aot;
        self
    }

    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn aot_ore_vein(
        &self,
    ) -> Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)> {
        self.aot_ore_vein.clone()
    }

    pub fn root(&self) -> u32 {
        self.root
    }

    #[inline(always)]
    pub(crate) fn nodes_ptr(&self) -> usize {
        std::sync::Arc::as_ptr(&self.nodes) as *const Node as usize
    }

    /// If `idx` is a plain unshifted `Node::Noise` (`shift_x == None && shift_z == None`)
    /// with finite scales, returns `(noise_idx, xz_scale, y_scale)`.
    pub(crate) fn pure_unshifted_noise(&self, idx: u32) -> Option<(u32, f64, f64)> {
        match self.nodes.get(idx as usize)? {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } if xz_scale.is_finite() && y_scale.is_finite() => Some((*noise, *xz_scale, *y_scale)),
            _ => None,
        }
    }

    /// True iff this density function's value never depends on `ctx.y` (2D XZ-only field).
    /// Conservative: returns `false` for any node that may observe `ctx.y`.
    pub fn is_y_independent(&self) -> bool {
        !self.depends_on_axis(self.root, Axis::Y)
    }

    /// True iff subgraph rooted at `root` never depends on `ctx.y`.
    pub(crate) fn is_node_y_independent(&self, root: u32) -> bool {
        !self.depends_on_axis(root, Axis::Y)
    }

    /// Match `Add(Gradient(Y), y_inv)` or `Add(y_inv, Gradient(Y))` (peeling `Cache`),
    /// returning `(tiling, from_c, to_c, from_v, to_v, y_inv_node, grad_is_left)`.
    /// Used by `PaletteSampler` (`EG7`) to batch Overworld `depth` across 16 quart columns.
    #[allow(clippy::type_complexity)]
    pub(crate) fn match_y_gradient_plus_yinv(
        &self,
    ) -> Option<(TilingMode, i32, i32, f32, f32, u32, bool)> {
        self.match_y_gradient_plus_yinv_at(self.root)
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn match_y_gradient_plus_yinv_at(
        &self,
        root: u32,
    ) -> Option<(TilingMode, i32, i32, f32, f32, u32, bool)> {
        let peel = |mut idx: u32| -> u32 {
            while let Node::Cache(inner) = self.nodes[idx as usize] {
                idx = inner;
            }
            idx
        };
        let Node::Binary(BinaryKind::Add, a, b) = self.nodes[peel(root) as usize] else {
            return None;
        };
        let a_p = peel(a);
        let b_p = peel(b);
        if let Node::Gradient {
            axis: Axis::Y,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } = self.nodes[a_p as usize]
        {
            if self.is_node_y_independent(b_p) {
                return Some((tiling, from_coordinate, to_coordinate, from_value, to_value, b_p, true));
            }
        }
        if let Node::Gradient {
            axis: Axis::Y,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } = self.nodes[b_p as usize]
        {
            if self.is_node_y_independent(a_p) {
                return Some((tiling, from_coordinate, to_coordinate, from_value, to_value, a_p, false));
            }
        }
        None
    }

    /// Batch-evaluate multiple subgraphs `roots` at 16 `(xs[k], y0, zs[k])` points in one
    /// shared bottom-up topological pass, evaluating shared subexpressions (`shift_x`, `shift_z`,
    /// `continents`, `erosion`, `ridges`) only ONCE across all roots.
    pub(crate) fn try_eval_nodes_batch16(
        &self,
        roots: &[u32],
        xs: &[i32; 16],
        y0: i32,
        zs: &[i32; 16],
        outs: &mut [[f32; 16]],
    ) -> bool {
        debug_assert_eq!(roots.len(), outs.len());
        let Some(&max_root) = roots.iter().max() else {
            return true;
        };
        let len = (max_root as usize) + 1;
        if len > self.nodes.len() {
            return false;
        }
        // Mark reachable nodes from all `roots` (top-down over topological order `child < parent`).
        let mut live_stack = [false; 256];
        let mut live_vec = Vec::new();
        let live: &mut [bool] = if len <= 256 {
            &mut live_stack[..len]
        } else {
            live_vec.resize(len, false);
            &mut live_vec[..]
        };
        for &r in roots {
            live[r as usize] = true;
        }
        for idx in (0..len).rev() {
            if !live[idx] {
                continue;
            }
            match &self.nodes[idx] {
                Node::Constant(_)
                | Node::BlendAlpha
                | Node::BlendOffset
                | Node::Gradient { .. }
                | Node::Shift { .. } => {}
                Node::Unary(_, a)
                | Node::BinaryConst(_, a, _, _)
                | Node::Clamp { input: a, .. }
                | Node::BlendDensity(a)
                | Node::Cache(a) => {
                    live[*a as usize] = true;
                }
                Node::Binary(_, a, b)
                | Node::Round { input: a, multiple: b, .. }
                | Node::Pow { base: a, exponent: b } => {
                    live[*a as usize] = true;
                    live[*b as usize] = true;
                }
                Node::Lerp { alpha, first, second } => {
                    live[*alpha as usize] = true;
                    live[*first as usize] = true;
                    live[*second as usize] = true;
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    live[*input as usize] = true;
                    live[*when_in_range as usize] = true;
                    live[*when_out_of_range as usize] = true;
                }
                Node::IntervalSelect { input, functions, .. } => {
                    live[*input as usize] = true;
                    for &f in functions {
                        live[f as usize] = true;
                    }
                }
                Node::Noise { shift_x, shift_z, .. } => {
                    if let Some(sx) = *shift_x {
                        live[sx as usize] = true;
                    }
                    if let Some(sz) = *shift_z {
                        live[sz as usize] = true;
                    }
                }
                Node::Spline(sp) => {
                    for h in &sp.headers {
                        live[h.coordinate as usize] = true;
                    }
                }
                Node::Slice { .. }
                | Node::Beardifier
                | Node::Interpolated { .. }
                | Node::FindTopSurface { .. }
                | Node::OldBlendedNoise(_)
                | Node::EndIsland(_)
                | Node::DistanceToPoint { .. } => return false,
            }
        }

        thread_local! {
            static BATCH16_SCRATCH: std::cell::RefCell<Vec<[f32; 16]>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        BATCH16_SCRATCH.with(|cell| {
            let mut vals = cell.borrow_mut();
            if vals.len() < len {
                vals.resize(len, [0.0f32; 16]);
            }
            let mut x_buf = [0.0f64; 16];
            let mut z_buf = [0.0f64; 16];
            for idx in 0..len {
                if !live[idx] {
                    continue;
                }
                let row: [f32; 16] = match &self.nodes[idx] {
                    Node::Constant(c) => [*c; 16],
                    Node::BlendAlpha => [1.0f32; 16],
                    Node::BlendOffset => [0.0f32; 16],
                    Node::Cache(a) | Node::BlendDensity(a) => vals[*a as usize],
                    Node::Unary(kind, a) => {
                        let src = vals[*a as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = kind.apply(src[k]);
                        }
                        r
                    }
                    Node::Binary(kind, a, b) => {
                        let va = vals[*a as usize];
                        let vb = vals[*b as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = binary(*kind, va[k], || vb[k]);
                        }
                        r
                    }
                    Node::BinaryConst(kind, a, c, const_is_left) => {
                        let va = vals[*a as usize];
                        let mut r = [0.0f32; 16];
                        if *const_is_left {
                            for k in 0..16 {
                                r[k] = binary(*kind, *c, || va[k]);
                            }
                        } else {
                            for k in 0..16 {
                                r[k] = binary(*kind, va[k], || *c);
                            }
                        }
                        r
                    }
                    Node::Clamp { input, min, max } => {
                        let src = vals[*input as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = mth::clamp_f32(src[k], *min, *max);
                        }
                        r
                    }
                    Node::Round { kind, input, multiple } => {
                        let vi = vals[*input as usize];
                        let vm = vals[*multiple as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = if vm[k] == 0.0 {
                                vi[k]
                            } else {
                                kind.round_to_integer(vi[k] / vm[k]) * vm[k]
                            };
                        }
                        r
                    }
                    Node::Pow { base, exponent } => {
                        let vb = vals[*base as usize];
                        let ve = vals[*exponent as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = (vb[k] as f64).powf(ve[k] as f64) as f32;
                        }
                        r
                    }
                    Node::Lerp { alpha, first, second } => {
                        let va = vals[*alpha as usize];
                        let vf = vals[*first as usize];
                        let vs = vals[*second as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let a = va[k];
                            r[k] = if a == 0.0 {
                                vf[k]
                            } else if a == 1.0 {
                                vs[k]
                            } else {
                                mth::lerp_f32(a, vf[k], vs[k])
                            };
                        }
                        r
                    }
                    Node::Gradient {
                        axis,
                        tiling,
                        from_coordinate,
                        to_coordinate,
                        from_value,
                        to_value,
                    } => {
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = gradient_at(
                                *axis,
                                *tiling,
                                *from_coordinate,
                                *to_coordinate,
                                *from_value,
                                *to_value,
                                FunctionContext::new(xs[k], y0, zs[k]),
                            );
                        }
                        r
                    }
                    Node::RangeChoice {
                        input,
                        min_inclusive,
                        max_exclusive,
                        when_in_range,
                        when_out_of_range,
                    } => {
                        let vi = vals[*input as usize];
                        let vin = vals[*when_in_range as usize];
                        let vout = vals[*when_out_of_range as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let v = vi[k];
                            r[k] = if v >= *min_inclusive && v < *max_exclusive {
                                vin[k]
                            } else {
                                vout[k]
                            };
                        }
                        r
                    }
                    Node::IntervalSelect { input, thresholds, functions } => {
                        let vi = vals[*input as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let v = vi[k];
                            let fi = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                            r[k] = vals[functions[fi] as usize][k];
                        }
                        r
                    }
                    Node::Noise { noise, xz_scale, y_scale, shift_x, shift_z } => {
                        match (*shift_x, *shift_z) {
                            (Some(sx), Some(sz)) => {
                                let vsx = vals[sx as usize];
                                let vsz = vals[sz as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale + vsx[k] as f64;
                                    z_buf[k] = zs[k] as f64 * *xz_scale + vsz[k] as f64;
                                }
                            }
                            (Some(sx), None) => {
                                let vsx = vals[sx as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale + vsx[k] as f64;
                                    z_buf[k] = zs[k] as f64 * *xz_scale;
                                }
                            }
                            (None, Some(sz)) => {
                                let vsz = vals[sz as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale;
                                    z_buf[k] = zs[k] as f64 * *xz_scale + vsz[k] as f64;
                                }
                            }
                            (None, None) => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale;
                                    z_buf[k] = zs[k] as f64 * *xz_scale;
                                }
                            }
                        }
                        let mut r = [0.0f32; 16];
                        self.noises[*noise as usize].get_xz_batch(
                            &x_buf,
                            y0 as f64 * *y_scale,
                            &z_buf,
                            &mut r,
                        );
                        r
                    }
                    Node::Shift { kind, noise } => {
                        let n = &self.noises[*noise as usize];
                        let mut r = [0.0f32; 16];
                        match kind {
                            ShiftKind::Shift => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * 0.25;
                                    z_buf[k] = zs[k] as f64 * 0.25;
                                }
                                n.get_xz_batch(&x_buf, y0 as f64 * 0.25, &z_buf, &mut r);
                                for v in &mut r {
                                    *v *= 4.0;
                                }
                            }
                            ShiftKind::ShiftA => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * 0.25;
                                    z_buf[k] = zs[k] as f64 * 0.25;
                                }
                                n.get_xz_batch(&x_buf, 0.0, &z_buf, &mut r);
                                for v in &mut r {
                                    *v *= 4.0;
                                }
                            }
                            ShiftKind::ShiftB => {
                                // `ShiftB` queries `n.get(z*0.25, x*0.25, 0.0)`: for 4×4 chunk
                                // grids (`zs` constant per 4-element row), hoist `(z*0.25, 0.0)`
                                // with SIMD `get_column` over the 4 `x` values per row.
                                let grouped_rows = zs[0] == zs[1]
                                    && zs[0] == zs[2]
                                    && zs[0] == zs[3]
                                    && zs[4] == zs[5]
                                    && zs[4] == zs[6]
                                    && zs[4] == zs[7]
                                    && zs[8] == zs[9]
                                    && zs[8] == zs[10]
                                    && zs[8] == zs[11]
                                    && zs[12] == zs[13]
                                    && zs[12] == zs[14]
                                    && zs[12] == zs[15];
                                if grouped_rows {
                                    for row in 0..4usize {
                                        let base = row * 4;
                                        let z_s = zs[base] as f64 * 0.25;
                                        n.get_column(
                                            z_s,
                                            0.0,
                                            |i| xs[base + i] as f64 * 0.25,
                                            &mut r[base..base + 4],
                                        );
                                    }
                                    for v in &mut r {
                                        *v *= 4.0;
                                    }
                                } else {
                                    for k in 0..16 {
                                        r[k] = 4.0
                                            * n.get(
                                                zs[k] as f64 * 0.25,
                                                xs[k] as f64 * 0.25,
                                                0.0,
                                            );
                                    }
                                }
                            }
                        }
                        r
                    }
                    Node::Spline(sp) => {
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = sp.eval(&mut |coord| vals[coord as usize][k]);
                        }
                        r
                    }
                    _ => unreachable!(),
                };
                vals[idx] = row;
            }
            for (dst, &r) in outs.iter_mut().zip(roots.iter()) {
                *dst = vals[r as usize];
            }
        });
        true
    }

    /// Batch-evaluate subgraph `root` at 16 `(xs[k], y0, zs[k])` points in one bottom-up
    /// topological pass, using 16-wide AVX-512 / 8-wide AVX2 `NoiseStack::get_xz_batch` (`EG7`).
    #[inline]
    pub(crate) fn try_eval_node_batch16(
        &self,
        root: u32,
        xs: &[i32; 16],
        y0: i32,
        zs: &[i32; 16],
        out: &mut [f32; 16],
    ) -> bool {
        self.try_eval_nodes_batch16(&[root], xs, y0, zs, std::slice::from_mut(out))
    }

    /// Convenience wrapper over [`Self::try_eval_node_batch16`] at `self.root`.
    #[inline]
    pub(crate) fn try_eval_batch16(
        &self,
        xs: &[i32; 16],
        y0: i32,
        zs: &[i32; 16],
        out: &mut [f32; 16],
    ) -> bool {
        self.try_eval_node_batch16(self.root, xs, y0, zs, out)
    }

    /// The root's interpolated layer `(cell_size_xz, cell_size_y)` (`layer_of`, the node under `squeeze`/`min`/`add`
    /// that the fill interpolates). `None` when no `interpolated` node is reached.
    pub fn interpolated_cell_size(&self) -> Option<(i32, i32)> {
        match &self.nodes[self.layer_of(self.root) as usize] {
            Node::Interpolated {
                cell_size_xz,
                cell_size_y,
                ..
            } => Some((*cell_size_xz, *cell_size_y)),
            _ => None,
        }
    }

    /// The noise stack a `Noise` node samples (`NoiseFunction`'s table index).
    #[inline(always)]
    pub(crate) fn noise_stack(&self, noise: u32) -> &NoiseStack {
        &self.noises[noise as usize]
    }

    /// The `BlendedNoise` + `FbmSet` pair an `OldBlendedNoise` node samples.
    #[inline(always)]
    pub(crate) fn blended_noise(&self, idx: u32) -> &(BlendedNoise, FbmSet) {
        &self.blended[idx as usize]
    }

    /// True when peeling `Interpolated`/`Cache` wrappers from `root` lands on a
    /// `Node::FindTopSurface` (which always returns an exact integer `f32` value).
    pub(crate) fn is_find_top_surface_inner(&self) -> bool {
        let mut idx = self.root;
        loop {
            match self.nodes[idx as usize] {
                Node::Cache(inner) | Node::Interpolated { input: inner, .. } => idx = inner,
                Node::FindTopSurface { .. } => return true,
                _ => return false,
            }
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn min_value(&self, idx: u32) -> f32 {
        self.min_v[idx as usize]
    }

    pub fn max_value(&self, idx: u32) -> f32 {
        self.max_v[idx as usize]
    }

    /// Whether evaluating node `idx` may produce NaN for some context
    /// (conservative compile-time analysis; see `Compiler::node_may_nan`).
    #[inline]
    pub(crate) fn may_be_nan(&self, idx: u32) -> bool {
        self.may_nan[idx as usize]
    }

    /// O(1) lookup of precomputed Y-invariance for node `idx` (matching `density_sampler::y_invariant`).
    #[inline]
    pub(crate) fn is_y_invariant_node(&self, idx: u32) -> bool {
        !self.depends_on_axis(idx, Axis::Y)
    }

    /// Whether node `idx`'s value may depend on `ctx`'s coordinate along `axis`
    /// (conservative: `true` unless the compile-time dependency analysis proves the
    /// coordinate cannot be observed — e.g. a `gradient` on another axis, a `slice`
    /// fixing this axis, a `noise` with zero scale on it and axis-independent shifts,
    /// or a branch pruned away at compile time). O(1).
    #[inline]
    pub(crate) fn depends_on_axis(&self, idx: u32, axis: Axis) -> bool {
        self.deps[idx as usize] & axis_bit(axis) != 0
    }

    /// Compile-time graph-reduction counters recorded while this function was compiled
    /// (dead-branch pruning and spline trimming). Benchmarks can read these to verify
    /// reduction actually fired without inspecting the graph.
    pub fn graph_reduction_stats(&self) -> GraphReductionStats {
        self.reduction_stats
    }

    pub(crate) fn node(&self, idx: u32) -> &Node {
        &self.nodes[idx as usize]
    }

    /// `(cell_size_xz, cell_size_y, input)` when `idx` is an `interpolated`
    /// node (`InterpolatedFunction`).
    pub fn interpolated(&self, idx: u32) -> Option<(i32, i32, u32)> {
        match self.nodes[idx as usize] {
            Node::Interpolated {
                input,
                cell_size_xz,
                cell_size_y,
            } => Some((cell_size_xz, cell_size_y, input)),
            _ => None,
        }
    }

    /// The innermost `interpolated` layer at or below `idx`, or `idx` itself —
    /// the node whose cell grid governs a column scan.
    /// Walk `idx` down to the innermost `interpolated` layer, unwrapping the
    /// nodes that a column scan must not let swallow the cell structure
    /// (`cache`/`interpolated`/`binary`/`unary`/`clamp`/`round`) and stop at
    /// the first node whose sampling is per-cell. `sample_cell_column` then
    /// evaluates that layer's input on the cell grid.
    ///
    /// `NoiseChunk`'s `final_density` is `add(min(postProcess(...), noodle),
    /// beardifier)` whose left arm is `squeeze(interpolated(...))`, so the
    /// innermost layer is two levels below the root.
    pub fn layer_of(&self, idx: u32) -> u32 {
        let mut cur = idx;
        for _ in 0..64 {
            match &self.nodes[cur as usize] {
                Node::Interpolated { .. } => return cur,
                Node::Cache(inner) | Node::BlendDensity(inner) => cur = *inner,
                Node::Unary(_, inner) => cur = *inner,
                Node::Binary(_, a, _) | Node::BinaryConst(_, a, _, _) => cur = *a,
                Node::Clamp { input, .. } => cur = *input,
                Node::Round { input, .. } => cur = *input,
                _ => return cur,
            }
        }
        cur
    }

    /// `true` when `idx` is a `cache` node (`CacheFunction`).
    pub fn is_cache(&self, idx: u32) -> bool {
        matches!(self.nodes[idx as usize], Node::Cache(_))
    }

    /// The `cache` node's input, when `idx` is one.
    pub fn cache_input(&self, idx: u32) -> Option<u32> {
        match self.nodes[idx as usize] {
            Node::Cache(input) => Some(input),
            _ => None,
        }
    }

    /// One point sample (`DensitySampler.sampleValue`).
    pub fn compute(&self, ctx: FunctionContext) -> f32 {
        self.eval(self.root, ctx)
    }

    /// [`DensityFunction::compute`] with the blender's samples for the blend nodes (`None` = unblended).
    pub fn compute_with(&self, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        self.eval_with(self.root, ctx, blend)
    }

    /// [`DensityFunction::compute_volume`] with the blender's samples for the blend nodes (`None` = unblended).
    pub fn compute_volume_with(&self, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        self.eval_volume_with(self.root, ctx.x, ctx.y, ctx.z, blend)
    }

    pub fn fill_array(&self, out: &mut [f32], points: &[FunctionContext]) {
        for (slot, ctx) in out.iter_mut().zip(points.iter()) {
            *slot = self.compute(*ctx);
        }
    }

    /// One sample through the *volume* path (`DensitySampler.sampleVolume` for
    /// a single-cell volume): `Noise` leaves use `Noise.addToVolume`
    /// (`NoiseFunction`) and an `interpolated` node collapses to its
    /// input, which is vanilla's `sizeX/sizeZ == 1` fast path
    /// (`InterpolatedFunction`). This is what
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn` samples
    /// (`NoiseBasedChunkGenerator`).
    pub fn compute_volume(&self, ctx: FunctionContext) -> f32 {
        self.eval_volume(self.root, ctx.x, ctx.y, ctx.z)
    }

    /// `InterpolatedFunction.Sampler.sampleVolume`'s cell-grid fast path
    /// (`InterpolatedFunction`, `sampleWithBlockStep` +
    /// `fillCell`): sample the `interpolated` node's input on its cell grid
    /// only — one evaluation per `cellSizeXz x cellSizeY x cellSizeXz` cell
    /// corner, not one per block — then trilinearly fill every block. That is
    /// the ~1/32 cost difference between vanilla and a naive per-block scan.
    ///
    /// `xs` / `zs` are block coordinates inside one column, `ys` the block
    /// range; the returned grid is `[size_z][size_x][size_y]` with the same
    /// block-index mapping as the caller's volume.
    ///
    /// This is `InterpolatedFunction.Sampler.sampleVolume` followed by the
    /// parents of the layer being evaluated per block
    /// (`InterpolatedFunction`): vanilla fills the interpolated
    /// layer's *buffer*, so every node above it — `squeeze`, `add`, the
    /// beardifier — still runs once per block on the interpolated value.
    pub fn sample_cell_column(
        &self,
        layer: u32,
        xs: &[i32],
        ys: &[i32],
        zs: &[i32],
    ) -> Vec<f32> {
        self.sample_cell_column_with(layer, xs, ys, zs, None)
    }

    /// Fill `out[i]` with [`Self::eval_volume_with`] at `(x, ys(i), z)` for all `i`, reusing the
    /// Y-invariant memo across the column (see [`Self::eval_find_top_surface_memo`]) so Y-independent
    /// subtrees are evaluated once per column instead of once per point. Bit-identical to per-point
    /// `eval_volume_with`: only nodes the compile-time `y_inv` table marks Y-independent are cached,
    /// and they are pure functions of `(x, z)` (the memo evaluator reproduces `eval_volume_with`'s
    /// volume semantics for noise leaves, interpolated collapse and blend nodes).
    #[allow(clippy::too_many_arguments)]
    fn fill_eval_volume_column(
        &self,
        idx: u32,
        x: i32,
        z: i32,
        blend: Option<&dyn BlendSamples>,
        ys: impl Fn(usize) -> i32,
        out: &mut [f32],
    ) {
        if out.len() > 1 {
            let mut filled = false;
            YINV_COL_MEMO.with(|cell| {
                if let Ok(mut memo) = cell.try_borrow_mut() {
                    memo.begin(self.nodes.len());
                    for (i, slot) in out.iter_mut().enumerate() {
                        *slot = self.eval_memo_node(
                            idx,
                            FunctionContext::new(x, ys(i), z),
                            x,
                            z,
                            blend,
                            true,
                            &mut memo,
                        );
                    }
                    filled = true;
                }
            });
            if filled {
                return;
            }
        }
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.eval_volume_with(idx, x, ys(i), z, blend);
        }
    }

    /// [`Self::sample_cell_column`] with the blender's samples for the blend nodes below `layer`.
    /// The corner grid of `layer`'s input over the cells of `xs`/`ys`/`zs`, the values `fillCell` interpolates
    /// (`InterpolatedFunction`): one input value per cell corner, with one extra cell on an axis whose
    /// last block is not cell-aligned.
    fn corner_grid(&self, layer: u32, xs: &[i32], ys: &[i32], zs: &[i32], blend: Option<&dyn BlendSamples>) -> CornerGrid {
        let (cell_xz, cell_y, input) = self.interpolated(layer).unwrap_or((4, 8, self.root));
        let min_cell_x = xs[0].div_euclid(cell_xz);
        let min_cell_y = ys[0].div_euclid(cell_y);
        let min_cell_z = zs[0].div_euclid(cell_xz);
        let max_cell_x = xs[xs.len() - 1].div_euclid(cell_xz);
        let max_cell_y = ys[ys.len() - 1].div_euclid(cell_y);
        let max_cell_z = zs[zs.len() - 1].div_euclid(cell_xz);
        let aligned = |b: i32, c: i32| b.rem_euclid(c) == 0;
        let count_x = max_cell_x - min_cell_x + 1 + if aligned(xs[xs.len() - 1], cell_xz) { 0 } else { 1 };
        let count_y = max_cell_y - min_cell_y + 1 + if aligned(ys[ys.len() - 1], cell_y) { 0 } else { 1 };
        let count_z = max_cell_z - min_cell_z + 1 + if aligned(zs[zs.len() - 1], cell_xz) { 0 } else { 1 };
        let mut grid = vec![0.0f32; (count_x * count_y * count_z) as usize];
        // Column-major fill in the same `(cz, cx, cy)` order as a per-corner loop:
        // each `(cx, cz)` column's Y corners are contiguous in `grid` and share one
        // Y-invariant memo session, so 2D coordinates/shift noises/splines over them
        // are sampled once per column instead of once per corner (bit-identical,
        // see `fill_eval_volume_column`).
        for cz in 0..count_z {
            for cx in 0..count_x {
                let base = ((cx + cz * count_x) * count_y) as usize;
                let count_y_usize = count_y as usize;
                self.fill_eval_volume_column(
                    input,
                    (min_cell_x + cx) * cell_xz,
                    (min_cell_z + cz) * cell_xz,
                    blend,
                    |cy| (min_cell_y + cy as i32) * cell_y,
                    &mut grid[base..base + count_y_usize],
                );
            }
        }
        CornerGrid {
            grid,
            count_x,
            count_y,
            count_z,
            min_cell: (min_cell_x, min_cell_y, min_cell_z),
            cell: (cell_xz, cell_y),
        }
    }

    /// Diagnostic: the eight corner values of every cell of `layer`'s grid over `xs`/`ys`/`zs`, as `(cell origin,
    /// [v000, v100, v010, v110, v001, v101, v011, v111])` in `fillCell`'s argument order.
    pub fn cell_corners(&self, layer: u32, xs: &[i32], ys: &[i32], zs: &[i32], blend: Option<&dyn BlendSamples>) -> Vec<((i32, i32, i32), [f32; 8])> {
        let g = self.corner_grid(layer, xs, ys, zs, blend);
        let gi = |cx: i32, cy: i32, cz: i32| (cy + (cx + cz * g.count_x) * g.count_y) as usize;
        let (cell_xz, cell_y) = g.cell;
        let mut out = Vec::new();
        for cz in 0..g.count_z - 1 {
            for cx in 0..g.count_x - 1 {
                for cy in 0..g.count_y - 1 {
                    let origin = (
                        (g.min_cell.0 + cx) * cell_xz,
                        (g.min_cell.1 + cy) * cell_y,
                        (g.min_cell.2 + cz) * cell_xz,
                    );
                    let v = |dx: i32, dy: i32, dz: i32| g.grid[gi(cx + dx, cy + dy, cz + dz)];
                    out.push((origin, [v(0, 0, 0), v(1, 0, 0), v(0, 1, 0), v(1, 1, 0), v(0, 0, 1), v(1, 0, 1), v(0, 1, 1), v(1, 1, 1)]));
                }
            }
        }
        out
    }

    pub fn sample_cell_column_with(
        &self,
        layer: u32,
        xs: &[i32],
        ys: &[i32],
        zs: &[i32],
        blend: Option<&dyn BlendSamples>,
    ) -> Vec<f32> {
        // `layer` is the innermost `interpolated` node (`layer_of`); its cell
        // size governs the grid.
        // `InterpolatedFunction`: the corner grid (see `corner_grid`).
        let CornerGrid {
            grid,
            count_x,
            count_y,
            count_z,
            min_cell: (min_cell_x, min_cell_y, min_cell_z),
            cell: (cell_xz, cell_y),
        } = self.corner_grid(layer, xs, ys, zs, blend);
        let gi = |cx: i32, cy: i32, cz: i32| (cy + (cx + cz * count_x) * count_y) as usize;

        // `Mth.lerp` in the order `fillCell` uses (`InterpolatedFunction`),
        // then the parents of the layer, per block.
        let cell_xz_inv = 1.0f32 / cell_xz as f32;
        let cell_y_inv = 1.0f32 / cell_y as f32;
        let mut out = Vec::with_capacity(xs.len() * ys.len() * zs.len());
        for &z in zs {
            let cz = (z.div_euclid(cell_xz) - min_cell_z) as usize;
            let nz = (cz + 1).min(count_z as usize - 1);
            let alpha_z = z.rem_euclid(cell_xz) as f32 * cell_xz_inv;
            for &x in xs {
                let cx = (x.div_euclid(cell_xz) - min_cell_x) as usize;
                let nx = (cx + 1).min(count_x as usize - 1);
                let alpha_x = x.rem_euclid(cell_xz) as f32 * cell_xz_inv;
                // `fillCell` walks y ascending *within a cell*, starting from
                // `v_0_ + valueStep * y0` and accumulating with `value +=
                // valueStep` (`InterpolatedFunction`). Reproduce
                // that accumulation rather than a `lerp`: the two differ in the
                // last bits, and the height oracle is bit-exact.
                let mut last_cy: Option<i32> = None;
                let mut ramp = 0.0f32;
                let mut value_step = 0.0f32;
                for &y in ys {
                    let cy = y.div_euclid(cell_y);
                    let cy_idx = (cy - min_cell_y) as usize;
                    let ny = (cy_idx + 1).min(count_y as usize - 1);
                    let offset = y.rem_euclid(cell_y) as f32;
                    let v000 = grid[gi(cx as i32, cy_idx as i32, cz as i32)];
                    let v100 = grid[gi(nx as i32, cy_idx as i32, cz as i32)];
                    let v010 = grid[gi(cx as i32, ny as i32, cz as i32)];
                    let v110 = grid[gi(nx as i32, ny as i32, cz as i32)];
                    let v001 = grid[gi(cx as i32, cy_idx as i32, nz as i32)];
                    let v101 = grid[gi(nx as i32, cy_idx as i32, nz as i32)];
                    let v011 = grid[gi(cx as i32, ny as i32, nz as i32)];
                    let v111 = grid[gi(nx as i32, ny as i32, nz as i32)];
                    let v00_ = mth::lerp_f32(alpha_z, v000, v001);
                    let v01_ = mth::lerp_f32(alpha_z, v010, v011);
                    let v10_ = mth::lerp_f32(alpha_z, v100, v101);
                    let v11_ = mth::lerp_f32(alpha_z, v110, v111);
                    let v_0_ = mth::lerp_f32(alpha_x, v00_, v10_);
                    let v_1_ = mth::lerp_f32(alpha_x, v01_, v11_);
                    if last_cy != Some(cy) {
                        last_cy = Some(cy);
                        value_step = (v_1_ - v_0_) * cell_y_inv;
                        ramp = v_0_ + value_step * offset;
                    } else {
                        ramp += value_step;
                    }
                    let full = self.eval_with_layer(self.root, FunctionContext::new(x, y, z), layer, ramp);
                    out.push(full);
                }
            }
        }
        out
    }

    /// The oracle-exact column: the whole tree evaluated at every block, with no
    /// interpolation. `InterpolatedFunction` only ever *replaces* corner values,
    /// so any nested layer inside `layer`'s input must interpolate on its own
    /// grid; until `sample_cell_column` models that, this is what the height
    /// query uses, and it matches vanilla bit-for-bit (see
    /// `--test structures base_height_matches`).
    pub fn sample_column_exact(&self, ys: &[i32], x: i32, z: i32) -> Vec<f32> {
        let mut out = vec![0.0f32; ys.len()];
        self.fill_eval_volume_column(self.root, x, z, None, |i| ys[i], &mut out);
        out
    }

    /// Evaluate `idx`, returning `subst` instead of the `layer` node's own
    /// value — the parents of an `interpolated` layer still run per block
    /// (`InterpolatedFunction`).
    fn eval_with_layer(&self, idx: u32, ctx: FunctionContext, layer: u32, subst: f32) -> f32 {
        if idx == layer {
            return subst;
        }
        self.eval_node(idx, ctx, &mut |cidx, cctx| {
            self.eval_with_layer(cidx, cctx, layer, subst)
        })
    }

    fn eval_volume(&self, idx: u32, x: i32, y: i32, z: i32) -> f32 {
        self.eval_volume_with(idx, x, y, z, None)
    }

    /// The volume evaluator with the blender's samples: the blend nodes read `blend` (BlendAlpha and
    /// BlendOffset at the block column, BlendDensity blends its input at the block, `Blender`);
    /// `None` evaluates them as an unblended tree (alpha 1, offset 0, density unchanged).
    fn eval_volume_with(&self, idx: u32, x: i32, y: i32, z: i32, blend: Option<&dyn BlendSamples>) -> f32 {
        match &self.nodes[idx as usize] {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } => {
                return self.noises[*noise as usize].add_to_volume(x, y, z, *xz_scale, *y_scale, 1.0)
            }
            Node::Interpolated { input, .. } => return self.eval_volume_with(*input, x, y, z, blend),
            Node::FindTopSurface { .. } => {
                return self.eval_find_top_surface_memo(idx, x, y, z, blend, true);
            }
            Node::BlendAlpha => {
                if let Some(b) = blend {
                    return b.alpha(x, z);
                }
            }
            Node::BlendOffset => {
                if let Some(b) = blend {
                    return b.offset(x, z);
                }
            }
            Node::BlendDensity(inner) => {
                if let Some(b) = blend {
                    let input = self.eval_volume_with(*inner, x, y, z, blend);
                    return b.density(x, y, z, input);
                }
            }
            _ => {}
        }
        self.eval_node(idx, FunctionContext::new(x, y, z), &mut |cidx, cctx| {
            self.eval_volume_with(cidx, cctx.x, cctx.y, cctx.z, blend)
        })
    }

    fn eval(&self, idx: u32, ctx: FunctionContext) -> f32 {
        self.eval_with(idx, ctx, None)
    }

    /// The point evaluator with the blender's samples (see [`Self::eval_volume_with`]).
    fn eval_with(&self, idx: u32, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        match &self.nodes[idx as usize] {
            Node::FindTopSurface { .. } => {
                return self.eval_find_top_surface_memo(idx, ctx.x, ctx.y, ctx.z, blend, false);
            }
            Node::BlendAlpha => {
                if let Some(b) = blend {
                    return b.alpha(ctx.x, ctx.z);
                }
            }
            Node::BlendOffset => {
                if let Some(b) = blend {
                    return b.offset(ctx.x, ctx.z);
                }
            }
            Node::BlendDensity(inner) => {
                if let Some(b) = blend {
                    let input = self.eval_with(*inner, ctx, blend);
                    return b.density(ctx.x, ctx.y, ctx.z, input);
                }
            }
            _ => {}
        }
        self.eval_node(idx, ctx, &mut |cidx, cctx| self.eval_with(cidx, cctx, blend))
    }

    /// Evaluate a `Node::FindTopSurface` with a TLS `y_inv` stamp memo so all Y-invariant
    /// subtrees (`shift_x/z`, `continents`, `erosion`, `ridges`, `offset`/`factor` splines)
    /// are computed at most once across `upper_bound` and all `probe_y` iterations (`FG3`).
    fn eval_find_top_surface_memo(
        &self,
        idx: u32,
        x: i32,
        y: i32,
        z: i32,
        blend: Option<&dyn BlendSamples>,
        volume_mode: bool,
    ) -> f32 {
        YINV_COL_MEMO.with(|cell| {
            let Ok(mut memo) = cell.try_borrow_mut() else {
                return self.eval_node(idx, FunctionContext::new(x, y, z), &mut |cidx, cctx| {
                    if volume_mode {
                        self.eval_volume_with(cidx, cctx.x, cctx.y, cctx.z, blend)
                    } else {
                        self.eval_with(cidx, cctx, blend)
                    }
                });
            };
            memo.begin(self.nodes.len());
            self.eval_memo_node(idx, FunctionContext::new(x, y, z), x, z, blend, volume_mode, &mut memo)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_memo_node(
        &self,
        idx: u32,
        ctx: FunctionContext,
        col_x: i32,
        col_z: i32,
        blend: Option<&dyn BlendSamples>,
        volume_mode: bool,
        memo: &mut YInvColMemo,
    ) -> f32 {
        let i = idx as usize;
        let cacheable = ctx.x == col_x && ctx.z == col_z && !self.depends_on_axis(idx, Axis::Y);
        if cacheable && memo.stamps[i] == memo.stamp {
            return memo.values[i];
        }
        let val = match &self.nodes[i] {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } if volume_mode => {
                self.noises[*noise as usize].add_to_volume(ctx.x, ctx.y, ctx.z, *xz_scale, *y_scale, 1.0)
            }
            Node::Interpolated { input, .. } if volume_mode => {
                self.eval_memo_node(*input, ctx, col_x, col_z, blend, volume_mode, memo)
            }
            Node::BlendAlpha => blend.map_or(1.0, |b| b.alpha(ctx.x, ctx.z)),
            Node::BlendOffset => blend.map_or(0.0, |b| b.offset(ctx.x, ctx.z)),
            Node::BlendDensity(inner) => {
                let v = self.eval_memo_node(*inner, ctx, col_x, col_z, blend, volume_mode, memo);
                blend.map_or(v, |b| b.density(ctx.x, ctx.y, ctx.z, v))
            }
            _ => self.eval_node(idx, ctx, &mut |cidx, cctx| {
                self.eval_memo_node(cidx, cctx, col_x, col_z, blend, volume_mode, memo)
            }),
        };
        if cacheable {
            memo.stamps[i] = memo.stamp;
            memo.values[i] = val;
        }
        val
    }

    /// Evaluate node `idx`; children go through `intercept` so `NoiseChunk` can
    /// substitute interpolators. The sampler's callback stays monomorphic
    /// through child and spline evaluation.
    pub fn eval_node(
        &self,
        idx: u32,
        ctx: FunctionContext,
        intercept: &mut (impl FnMut(u32, FunctionContext) -> f32 + ?Sized),
    ) -> f32 {
        match &self.nodes[idx as usize] {
            Node::Constant(v) => *v,
            Node::Unary(kind, input) => kind.apply(intercept(*input, ctx)),
            Node::Binary(kind, left, right) => {
                let a = intercept(*left, ctx);
                // `MinSampler`/`MaxSampler.sampleValue` (`BinaryFunction`)
                // skip the right operand entirely when the left is already
                // beyond its bound, so the right side is never evaluated.
                match kind {
                    BinaryKind::Min if a <= self.min_v[*right as usize] => return a,
                    BinaryKind::Max if a >= self.max_v[*right as usize] => return a,
                    _ => {}
                }
                // (short-circuits above use our derived Interval bounds)
                binary(*kind, a, || intercept(*right, ctx))
            }
            Node::BinaryConst(kind, other, c, value_is_left) => {
                let v = intercept(*other, ctx);
                let (left, right) = if *value_is_left { (*c, v) } else { (v, *c) };
                binary(*kind, left, || right)
            }
            Node::Clamp { input, min, max } => mth::clamp_f32(intercept(*input, ctx), *min, *max),
            Node::Round {
                kind,
                input,
                multiple,
            } => {
                let input_value = intercept(*input, ctx);
                let multiple_value = intercept(*multiple, ctx);
                // `RoundFunction.Sampler.apply` (`RoundFunction`).
                if multiple_value == 0.0 {
                    input_value
                } else {
                    kind.round_to_integer(input_value / multiple_value) * multiple_value
                }
            }
            Node::Pow { base, exponent } => {
                let b = intercept(*base, ctx) as f64;
                let e = intercept(*exponent, ctx) as f64;
                b.powf(e) as f32
            }
            Node::Lerp {
                alpha,
                first,
                second,
            } => {
                // `LerpFunction.Sampler.sampleValue` (`LerpFunction`):
                // alpha 0 and 1 return a branch untouched — the branch is NOT
                // evaluated through `lerp`, which matters in f32.
                let a = intercept(*alpha, ctx);
                if a == 0.0 {
                    return intercept(*first, ctx);
                }
                if a == 1.0 {
                    return intercept(*second, ctx);
                }
                mth::lerp_f32(a, intercept(*first, ctx), intercept(*second, ctx))
            }
            Node::Gradient {
                axis,
                tiling,
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
            } => gradient_at(
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
                ctx,
            ),
            Node::Slice {
                axis,
                coordinate,
                input,
            } => {
                let mut sample = ctx;
                match axis {
                    Axis::X => sample.x = *coordinate,
                    Axis::Y => sample.y = *coordinate,
                    Axis::Z => sample.z = *coordinate,
                }
                intercept(*input, sample)
            }
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_z,
            } => {
                // `NoiseFunction.Sampler` / `ShiftedXzSampler.sampleValue`
                // (`NoiseFunction`).
                let x =
                    ctx.x as f64 * *xz_scale + shift_x.map_or(0.0, |s| intercept(s, ctx) as f64);
                let y = ctx.y as f64 * *y_scale;
                let z =
                    ctx.z as f64 * *xz_scale + shift_z.map_or(0.0, |s| intercept(s, ctx) as f64);
                self.noises[*noise as usize].get(x, y, z)
            }
            Node::Shift { kind, noise } => {
                let n = &self.noises[*noise as usize];
                match kind {
                    // `Shift`: `NoiseFunction(noise, .25, .25)`, then `* 4`.
                    ShiftKind::Shift => {
                        4.0 * n.get(ctx.x as f64 * 0.25, ctx.y as f64 * 0.25, ctx.z as f64 * 0.25)
                    }
                    // `ShiftA`: `NoiseFunction(noise, .25, 0.0)`, then `* 4`.
                    ShiftKind::ShiftA => 4.0 * n.get(ctx.x as f64 * 0.25, 0.0, ctx.z as f64 * 0.25),
                    // `ShiftB`: `noise.get(z*.25, x*.25, 0) * 4`.
                    ShiftKind::ShiftB => 4.0 * n.get(ctx.z as f64 * 0.25, ctx.x as f64 * 0.25, 0.0),
                }
            }
            Node::BlendAlpha => 1.0,
            Node::BlendOffset => 0.0,
            Node::Beardifier => self
                .beardifier
                .as_ref()
                .map_or(0.0, |b| b.compute(ctx.x, ctx.y, ctx.z) as f32),
            Node::BlendDensity(inner) => intercept(*inner, ctx),
            Node::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let v = intercept(*input, ctx);
                if v >= *min_inclusive && v < *max_exclusive {
                    intercept(*when_in_range, ctx)
                } else {
                    intercept(*when_out_of_range, ctx)
                }
            }
            Node::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                // `IntervalSelectFunction.selectSamplerIndex`
                // (`IntervalSelectFunction`): the first threshold
                // above the input, else the last function.
                let v = intercept(*input, ctx);
                let i = thresholds
                    .iter()
                    .position(|t| v < *t)
                    .unwrap_or(thresholds.len());
                intercept(functions[i], ctx)
            }
            Node::Spline(s) => s.eval(&mut |coord| intercept(coord, ctx)),
            // `CacheFunction` is a compile-time dedup marker and samples as its
            // input. `InterpolatedFunction.Sampler.sampleValue`
            // (`InterpolatedFunction`) is NOT the identity at a
            // point: it trilinearly interpolates the cell the point sits in
            // from the cell's eight corners. That matters for
            // `chunk_surface_level`, which 26.3 wraps in
            // `interpolated(…, 16, 1)`.
            Node::Cache(input) => intercept(*input, ctx),
            Node::Interpolated {
                input,
                cell_size_xz,
                cell_size_y,
            } => {
                let cell_xz = *cell_size_xz;
                let cell_y = *cell_size_y;
                let x_in_cell = ctx.x.rem_euclid(cell_xz);
                let y_in_cell = ctx.y.rem_euclid(cell_y);
                let z_in_cell = ctx.z.rem_euclid(cell_xz);
                if x_in_cell == 0 && y_in_cell == 0 && z_in_cell == 0 {
                    return intercept(*input, ctx);
                }
                let base_x = ctx.x - x_in_cell;
                let base_y = ctx.y - y_in_cell;
                let base_z = ctx.z - z_in_cell;
                let mut corner = |dx: i32, dy: i32, dz: i32| {
                    intercept(
                        *input,
                        FunctionContext::new(
                            base_x + dx * cell_xz,
                            base_y + dy * cell_y,
                            base_z + dz * cell_xz,
                        ),
                    )
                };
                let v000 = corner(0, 0, 0);
                let v100 = corner(1, 0, 0);
                let v010 = corner(0, 1, 0);
                let v110 = corner(1, 1, 0);
                let v001 = corner(0, 0, 1);
                let v101 = corner(1, 0, 1);
                let v011 = corner(0, 1, 1);
                let v111 = corner(1, 1, 1);
                mth::lerp3_f32(
                    x_in_cell as f32 / cell_xz as f32,
                    y_in_cell as f32 / cell_y as f32,
                    z_in_cell as f32 / cell_xz as f32,
                    v000, v100, v010, v110, v001, v101, v011, v111,
                )
            }
            Node::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                // `FindTopSurfaceFunction.findSurfaceFrom`
                // (`FindTopSurfaceFunction`).
                let upper = intercept(*upper_bound, ctx);
                let top_y = mth::floor_f32(upper / *cell_height as f32) * *cell_height;
                if top_y <= *lower_bound {
                    return *lower_bound as f32;
                }
                // Zero-asset runtime algebraic fast path (`FG3`): match
                // `c_outer * QuarterNegative((gradient_y + offset_yinv) * factor_yinv)`
                // (standard Overworld `initial_density_without_jaggedness`), hoisting
                // `offset` and `factor` out of the `probe_y` loop and jumping directly
                // to the linear crossing verified in exact `f32`.
                if let Some(pat) = self.match_find_top_surface_linear(*density) {
                    let probe_ctx = FunctionContext::new(ctx.x, top_y, ctx.z);
                    let off = intercept(pat.offset_node, probe_ctx);
                    let fac = intercept(pat.factor_node, probe_ctx);
                    let eval_y = |py: i32| -> f32 {
                        let g = gradient_at(
                            Axis::Y,
                            TilingMode::ClampToEdge,
                            pat.from_c,
                            pat.to_c,
                            pat.from_v,
                            pat.to_v,
                            FunctionContext::new(ctx.x, py, ctx.z),
                        );
                        let sum = if pat.grad_is_left { g + off } else { off + g };
                        let prod = if pat.sum_is_left {
                            binary(BinaryKind::Mul, sum, || fac)
                        } else {
                            binary(BinaryKind::Mul, fac, || sum)
                        };
                        let q = UnaryKind::QuarterNegative.apply(prod);
                        if pat.c_is_left {
                            binary(BinaryKind::Mul, pat.c_outer, || q)
                        } else {
                            binary(BinaryKind::Mul, q, || pat.c_outer)
                        }
                    };
                    let step = *cell_height;
                    let lo_y = *lower_bound;
                    // Monotone decreasing gradient (`to_v < from_v`, `from_c < to_c`, `fac > 0`, `c_outer > 0`):
                    // compute linear crossing and verify exact f32 boundary (`probe_y + step <= 0 && probe_y > 0`).
                    if fac > 0.0
                        && pat.c_outer > 0.0
                        && pat.from_c < pat.to_c
                        && pat.to_v < pat.from_v
                        && step > 0
                        && off.is_finite()
                        && fac.is_finite()
                    {
                        let slope = (pat.to_v - pat.from_v) / (pat.to_c - pat.from_c) as f32;
                        let y_cross = pat.from_c as f32 + (-off - pat.from_v) / slope;
                        if y_cross.is_finite() {
                            // Align `cand` to `top_y - k * step` just above `y_cross`.
                            let raw_start = (y_cross.ceil() as i32).saturating_add(step);
                            let mut probe_y = if raw_start >= top_y {
                                top_y
                            } else {
                                let rem = (top_y - raw_start).rem_euclid(step);
                                (raw_start + rem).min(top_y)
                            };
                            // Verify we didn't jump below an already-positive step.
                            if probe_y >= top_y || eval_y(probe_y) <= 0.0 {
                                while probe_y >= lo_y {
                                    if eval_y(probe_y) > 0.0 {
                                        return probe_y as f32;
                                    }
                                    probe_y -= step;
                                }
                                return lo_y as f32;
                            }
                        }
                    }
                    let mut probe_y = top_y;
                    while probe_y >= lo_y {
                        if eval_y(probe_y) > 0.0 {
                            return probe_y as f32;
                        }
                        probe_y -= step;
                    }
                    return lo_y as f32;
                }
                let mut probe_y = top_y;
                while probe_y >= *lower_bound {
                    let sample = FunctionContext::new(ctx.x, probe_y, ctx.z);
                    if intercept(*density, sample) > 0.0 {
                        return probe_y as f32;
                    }
                    probe_y -= *cell_height;
                }
                *lower_bound as f32
            }
            Node::OldBlendedNoise(i) => {
                let (blended, fbm) = &self.blended[*i as usize];
                blended.compute(fbm, ctx.x, ctx.y, ctx.z)
            }
            // `EndIslandFunction.Sampler.sampleValue`
            // (`EndIslandFunction`).
            Node::EndIsland(i) => {
                let n = &self.islands[*i as usize];
                (end_height(n, ctx.x / 8, ctx.z / 8) - 8.0) / 128.0
            }
            Node::DistanceToPoint { x, y, z, metric } => {
                metric.compute((*x - ctx.x) as f32, (*y - ctx.y) as f32, (*z - ctx.z) as f32)
            }
        }
    }
}

/// `BinaryFunction`'s point-sample bodies (`BinaryFunction`): `MUL`/`DIV`
/// short-circuit a zero left operand.
#[inline]
pub(crate) fn binary(kind: BinaryKind, left: f32, right: impl FnOnce() -> f32) -> f32 {
    match kind {
        BinaryKind::Add => left + right(),
        BinaryKind::Sub => left - right(),
        BinaryKind::Mul => {
            if left == 0.0 {
                0.0
            } else {
                left * right()
            }
        }
        BinaryKind::Div => {
            if left == 0.0 {
                0.0
            } else {
                left / right()
            }
        }
        BinaryKind::Min => left.min(right()),
        BinaryKind::Max => left.max(right()),
    }
}

/// `GradientFunction.compute` per `TilingMode` (`GradientFunction`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn gradient_at(
    axis: Axis,
    tiling: TilingMode,
    from_coordinate: i32,
    to_coordinate: i32,
    from_value: f32,
    to_value: f32,
    ctx: FunctionContext,
) -> f32 {
    let coordinate_range = to_coordinate - from_coordinate;
    let coordinate_factor = (to_value - from_value) / coordinate_range as f32;
    let coordinate = axis.choose(ctx.x, ctx.y, ctx.z);
    match tiling {
        TilingMode::ClampToEdge => {
            let min_coordinate = from_coordinate.min(to_coordinate);
            let max_coordinate = from_coordinate.max(to_coordinate);
            let relative = coordinate.clamp(min_coordinate, max_coordinate) - from_coordinate;
            from_value + relative as f32 * coordinate_factor
        }
        TilingMode::Repeat => {
            let relative = coordinate - from_coordinate;
            from_value + relative.rem_euclid(coordinate_range) as f32 * coordinate_factor
        }
        TilingMode::MirroredRepeat => {
            let relative = coordinate - from_coordinate;
            let tile_index = relative.div_euclid(coordinate_range);
            let local = relative - tile_index * coordinate_range;
            if tile_index & 1 == 0 {
                from_value + local as f32 * coordinate_factor
            } else {
                from_value + (coordinate_range - local) as f32 * coordinate_factor
            }
        }
    }
}

/// Per-thread stamp buffer for Y-invariant node memoization inside `FindTopSurface`.
struct YInvColMemo {
    stamp: u32,
    stamps: Vec<u32>,
    values: Vec<f32>,
}

impl YInvColMemo {
    fn new() -> Self {
        Self {
            stamp: 0,
            stamps: Vec::new(),
            values: Vec::new(),
        }
    }

    #[inline]
    fn begin(&mut self, node_count: usize) {
        if self.stamps.len() < node_count {
            self.stamps.resize(node_count, 0);
            self.values.resize(node_count, 0.0);
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.stamps.fill(0);
            self.stamp = 1;
        }
    }
}

thread_local! {
    static YINV_COL_MEMO: std::cell::RefCell<YInvColMemo> =
        std::cell::RefCell::new(YInvColMemo::new());
}

struct FindTopSurfaceLinear {
    c_outer: f32,
    c_is_left: bool,
    from_c: i32,
    to_c: i32,
    from_v: f32,
    to_v: f32,
    offset_node: u32,
    factor_node: u32,
    grad_is_left: bool,
    sum_is_left: bool,
}

impl DensityFunction {
    #[inline]
    fn peel_cache_idx(&self, mut idx: u32) -> u32 {
        while let Node::Cache(inner) = self.nodes[idx as usize] {
            idx = inner;
        }
        idx
    }

    fn match_find_top_surface_linear(&self, root: u32) -> Option<FindTopSurfaceLinear> {
        let Node::BinaryConst(BinaryKind::Mul, q_node, c_outer, c_is_left) =
            self.nodes[self.peel_cache_idx(root) as usize]
        else {
            return None;
        };
        let Node::Unary(UnaryKind::QuarterNegative, prod_node) =
            self.nodes[self.peel_cache_idx(q_node) as usize]
        else {
            return None;
        };
        let Node::Binary(BinaryKind::Mul, ma, mb) =
            self.nodes[self.peel_cache_idx(prod_node) as usize]
        else {
            return None;
        };
        let (sum_node, factor_node, sum_is_left) = if self.is_y_invariant_node(mb) {
            (ma, mb, true)
        } else if self.is_y_invariant_node(ma) {
            (mb, ma, false)
        } else {
            return None;
        };
        let Node::Binary(BinaryKind::Add, aa, ab) =
            self.nodes[self.peel_cache_idx(sum_node) as usize]
        else {
            return None;
        };
        let match_grad = |idx: u32| -> Option<(i32, i32, f32, f32)> {
            match self.nodes[self.peel_cache_idx(idx) as usize] {
                Node::Gradient {
                    axis: Axis::Y,
                    tiling: TilingMode::ClampToEdge,
                    from_coordinate,
                    to_coordinate,
                    from_value,
                    to_value,
                } => Some((from_coordinate, to_coordinate, from_value, to_value)),
                _ => None,
            }
        };
        if let Some((from_c, to_c, from_v, to_v)) = match_grad(aa)
            && self.is_y_invariant_node(ab)
        {
            return Some(FindTopSurfaceLinear {
                c_outer,
                c_is_left,
                from_c,
                to_c,
                from_v,
                to_v,
                offset_node: ab,
                factor_node,
                grad_is_left: true,
                sum_is_left,
            });
        }
        if let Some((from_c, to_c, from_v, to_v)) = match_grad(ab)
            && self.is_y_invariant_node(aa)
        {
            return Some(FindTopSurfaceLinear {
                c_outer,
                c_is_left,
                from_c,
                to_c,
                from_v,
                to_v,
                offset_node: aa,
                factor_node,
                grad_is_left: false,
                sum_is_left,
            });
        }
        None
    }
}

/// ABA-safe identity fingerprint of a `SimplexNoise` for TLS caching (`FG9`).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct IslandKey {
    perms_head: u64,
    offset_x: u64,
    offset_y: u64,
}

impl IslandKey {
    #[inline]
    fn of(island: &SimplexNoise) -> Self {
        let head = u64::from_le_bytes([
            island.base.perms[0],
            island.base.perms[1],
            island.base.perms[2],
            island.base.perms[3],
            island.base.perms[4],
            island.base.perms[5],
            island.base.perms[6],
            island.base.perms[7],
        ]);
        Self {
            perms_head: head,
            offset_x: island.base.offset_x.to_bits(),
            offset_y: island.base.offset_y.to_bits(),
        }
    }
}

const END_HEIGHT_CACHE_LEN: usize = 128;
const END_THRESH_CACHE_LEN: usize = 1024;

struct EndIslandTlsCache {
    height_keys: [(IslandKey, i32, i32, bool); END_HEIGHT_CACHE_LEN],
    height_vals: [f32; END_HEIGHT_CACHE_LEN],
    thresh_keys: [(IslandKey, i64, i64, bool); END_THRESH_CACHE_LEN],
    thresh_vals: [bool; END_THRESH_CACHE_LEN],
}

impl EndIslandTlsCache {
    fn new() -> Self {
        Self {
            height_keys: [(IslandKey::default(), 0, 0, false); END_HEIGHT_CACHE_LEN],
            height_vals: [0.0; END_HEIGHT_CACHE_LEN],
            thresh_keys: [(IslandKey::default(), 0, 0, false); END_THRESH_CACHE_LEN],
            thresh_vals: [false; END_THRESH_CACHE_LEN],
        }
    }
}

thread_local! {
    static END_ISLAND_CACHE: std::cell::RefCell<EndIslandTlsCache> =
        std::cell::RefCell::new(EndIslandTlsCache::new());
}

/// `EndIslandFunction.getHeightValue` (`EndIslandFunction`) with ABA-safe TLS caching
/// of both `(section_x, section_z)` results and `island.get_2d(tx, tz) < -0.9` tiles (`FG9`).
fn end_height(island: &SimplexNoise, section_x: i32, section_z: i32) -> f32 {
    let key = IslandKey::of(island);
    let h_slot = ((section_x.wrapping_mul(31) ^ section_z.wrapping_mul(131)) as usize)
        & (END_HEIGHT_CACHE_LEN - 1);
    END_ISLAND_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let entry = cache.height_keys[h_slot];
        if entry.3 && entry.0 == key && entry.1 == section_x && entry.2 == section_z {
            return cache.height_vals[h_slot];
        }
        let chunk_x = section_x / 2;
        let chunk_z = section_z / 2;
        let sub_x = section_x % 2;
        let sub_z = section_z % 2;
        let mut doffs = -100.0f32;
        for xo in -12..=12i32 {
            for zo in -12..=12i32 {
                let total_x = chunk_x as i64 + xo as i64;
                let total_z = chunk_z as i64 + zo as i64;
                if total_x * total_x + total_z * total_z > 4096 {
                    let t_slot = (((total_x as usize).wrapping_mul(73856093))
                        ^ ((total_z as usize).wrapping_mul(19349663)))
                        & (END_THRESH_CACHE_LEN - 1);
                    let te = cache.thresh_keys[t_slot];
                    let has_island = if te.3 && te.0 == key && te.1 == total_x && te.2 == total_z {
                        cache.thresh_vals[t_slot]
                    } else {
                        let v = island.get_2d(total_x as f64, total_z as f64) < -0.9;
                        cache.thresh_keys[t_slot] = (key, total_x, total_z, true);
                        cache.thresh_vals[t_slot] = v;
                        v
                    };
                    if has_island {
                        let island_size = (mth::abs_f32(total_x as f32) * 3439.0
                            + mth::abs_f32(total_z as f32) * 147.0)
                            % 13.0
                            + 9.0;
                        let xd = sub_x as f32 - xo as f32 * 2.0;
                        let zd = sub_z as f32 - zo as f32 * 2.0;
                        let new_doffs = mth::clamp_f32(
                            100.0 - mth::sqrt_f32(xd * xd + zd * zd) * island_size,
                            -100.0,
                            80.0,
                        );
                        doffs = mth::java_max_f32(doffs, new_doffs);
                    }
                }
            }
        }
        cache.height_keys[h_slot] = (key, section_x, section_z, true);
        cache.height_vals[h_slot] = doffs;
        doffs
    })
}

fn ty_name(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

fn canon(s: &str) -> String {
    if s.contains(':') {
        s.to_string()
    } else {
        format!("minecraft:{s}")
    }
}

/// Structural hash-consing key for pure, cache-free AST nodes so identical
/// inline sub-expressions share one DAG node (never merging `Cache` or `Interpolated`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PureNodeKey {
    Constant(u32),
    Unary(UnaryKind, u32),
    Binary(BinaryKind, u32, u32),
    BinaryConst(BinaryKind, u32, u32, bool),
    Clamp { input: u32, min: u32, max: u32 },
    Round { kind: RoundKind, input: u32, multiple: u32 },
    Pow { base: u32, exponent: u32 },
    Lerp { alpha: u32, first: u32, second: u32 },
    Gradient {
        axis: Axis,
        tiling: TilingMode,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: u32,
        to_value: u32,
    },
    Slice { axis: Axis, coordinate: i32, input: u32 },
    Noise {
        noise: u32,
        xz_scale: u64,
        y_scale: u64,
        shift_x: Option<u32>,
        shift_z: Option<u32>,
    },
    Shift { kind: ShiftKind, noise: u32 },
    BlendAlpha,
    BlendOffset,
    Beardifier,
    BlendDensity(u32),
    RangeChoice {
        input: u32,
        min_inclusive: u32,
        max_exclusive: u32,
        when_in_range: u32,
        when_out_of_range: u32,
    },
    DistanceToPoint { x: i32, y: i32, z: i32, metric: DistanceMetric },
}

fn pure_node_key(node: &Node) -> Option<PureNodeKey> {
    Some(match *node {
        Node::Constant(v) => PureNodeKey::Constant(v.to_bits()),
        Node::Unary(k, a) => PureNodeKey::Unary(k, a),
        Node::Binary(k, a, b) => PureNodeKey::Binary(k, a, b),
        Node::BinaryConst(k, o, c, l) => PureNodeKey::BinaryConst(k, o, c.to_bits(), l),
        Node::Clamp { input, min, max } => PureNodeKey::Clamp {
            input,
            min: min.to_bits(),
            max: max.to_bits(),
        },
        Node::Round { kind, input, multiple } => PureNodeKey::Round { kind, input, multiple },
        Node::Pow { base, exponent } => PureNodeKey::Pow { base, exponent },
        Node::Lerp { alpha, first, second } => PureNodeKey::Lerp { alpha, first, second },
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => PureNodeKey::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value: from_value.to_bits(),
            to_value: to_value.to_bits(),
        },
        Node::Slice { axis, coordinate, input } => PureNodeKey::Slice { axis, coordinate, input },
        Node::Noise { noise, xz_scale, y_scale, shift_x, shift_z } => PureNodeKey::Noise {
            noise,
            xz_scale: xz_scale.to_bits(),
            y_scale: y_scale.to_bits(),
            shift_x,
            shift_z,
        },
        Node::Shift { kind, noise } => PureNodeKey::Shift { kind, noise },
        Node::BlendAlpha => PureNodeKey::BlendAlpha,
        Node::BlendOffset => PureNodeKey::BlendOffset,
        Node::Beardifier => PureNodeKey::Beardifier,
        Node::BlendDensity(inner) => PureNodeKey::BlendDensity(inner),
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => PureNodeKey::RangeChoice {
            input,
            min_inclusive: min_inclusive.to_bits(),
            max_exclusive: max_exclusive.to_bits(),
            when_in_range,
            when_out_of_range,
        },
        Node::DistanceToPoint { x, y, z, metric } => PureNodeKey::DistanceToPoint { x, y, z, metric },
        Node::Cache(_)
        | Node::Interpolated { .. }
        | Node::IntervalSelect { .. }
        | Node::Spline(_)
        | Node::FindTopSurface { .. }
        | Node::OldBlendedNoise(_)
        | Node::EndIsland(_) => return None,
    })
}

/// Compiles one density document into a [`DensityFunction`].
pub struct Compiler<'a> {
    pub density_json: &'a FxHashMap<String, Value>,
    pub noise_params: &'a FxHashMap<String, NoiseParameters>,
    pub seed: i64,
    pub use_legacy: bool,
    pub turbo_noise: bool,
    pub positional: mc_random::PositionalRandomFactory,
    nodes: Vec<Node>,
    /// Per-node conservative bounds / may-be-NaN / axis-dependency analysis, parallel to
    /// `nodes` (index-aligned, appended by `push` for every emitted node). Bounds are
    /// sanitized and widened before storage, so pruning decisions can trust them.
    min_v: Vec<f32>,
    max_v: Vec<f32>,
    may_nan: Vec<bool>,
    deps: Vec<u8>,
    reduction: GraphReductionStats,
    cse: FxHashMap<PureNodeKey, u32>,
    named: FxHashMap<String, u32>,
    noise_by_id: FxHashMap<String, u32>,
    noises: Vec<NoiseStack>,
    blended: Vec<(BlendedNoise, FbmSet)>,
    islands: Vec<SimplexNoise>,
}

impl<'a> Compiler<'a> {
    pub fn new(
        density_json: &'a FxHashMap<String, Value>,
        noise_params: &'a FxHashMap<String, NoiseParameters>,
        seed: i64,
        use_legacy: bool,
        positional: mc_random::PositionalRandomFactory,
    ) -> Self {
        Self::new_with_turbo(density_json, noise_params, seed, use_legacy, false, positional)
    }

    pub fn new_with_turbo(
        density_json: &'a FxHashMap<String, Value>,
        noise_params: &'a FxHashMap<String, NoiseParameters>,
        seed: i64,
        use_legacy: bool,
        turbo_noise: bool,
        positional: mc_random::PositionalRandomFactory,
    ) -> Self {
        Self {
            density_json,
            noise_params,
            seed,
            use_legacy,
            turbo_noise,
            positional,
            nodes: Vec::new(),
            min_v: Vec::new(),
            max_v: Vec::new(),
            may_nan: Vec::new(),
            deps: Vec::new(),
            reduction: GraphReductionStats::default(),
            cse: FxHashMap::default(),
            named: FxHashMap::default(),
            noise_by_id: FxHashMap::default(),
            noises: Vec::new(),
            blended: Vec::new(),
            islands: Vec::new(),
        }
    }

    fn push(&mut self, n: Node) -> u32 {
        // Compile-time dead-branch pruning, decided from the already-analyzed child
        // subgraphs. A pruned node is never emitted (and never recorded in the CSE map):
        // the caller gets the surviving child's index directly. Every decision goes
        // through the pure helpers above and reads only sanitized, widened bounds.
        match &n {
            Node::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let input = *input;
                match range_choice_branch(
                    self.min_v[input as usize],
                    self.max_v[input as usize],
                    self.may_nan[input as usize],
                    *min_inclusive,
                    *max_exclusive,
                ) {
                    Some(RangeBranch::InRange) => {
                        self.reduction.range_choice_to_in_range += 1;
                        self.reduction.total_pruned += 1;
                        return *when_in_range;
                    }
                    Some(RangeBranch::OutOfRange) => {
                        self.reduction.range_choice_to_out_of_range += 1;
                        self.reduction.total_pruned += 1;
                        return *when_out_of_range;
                    }
                    None => {}
                }
            }
            Node::IntervalSelect { input, thresholds, functions } => {
                if !functions.is_empty()
                    && functions.len() == thresholds.len() + 1
                    && thresholds.windows(2).all(|w| w[0] <= w[1])
                {
                    let input = *input;
                    let (first, last) = interval_select_kept_range(
                        self.min_v[input as usize],
                        self.max_v[input as usize],
                        self.may_nan[input as usize],
                        thresholds,
                    );
                    if first == last {
                        self.reduction.interval_select_to_function += 1;
                        self.reduction.total_pruned += 1;
                        return functions[first];
                    }
                    if first > 0 || last + 1 < functions.len() {
                        self.reduction.interval_select_thresholds_dropped +=
                            (first + (functions.len() - 1 - last)) as u32;
                        self.reduction.total_pruned += 1;
                        let trimmed_thresholds = thresholds[first..last].to_vec();
                        let trimmed_functions = functions[first..=last].to_vec();
                        return self.push(Node::IntervalSelect {
                            input,
                            thresholds: trimmed_thresholds,
                            functions: trimmed_functions,
                        });
                    }
                }
            }
            Node::Clamp { input, min, max } => {
                let input = *input;
                match clamp_prune(
                    self.min_v[input as usize],
                    self.max_v[input as usize],
                    self.may_nan[input as usize],
                    *min,
                    *max,
                ) {
                    Some(ClampPrune::Identity) => {
                        self.reduction.clamp_identity += 1;
                        self.reduction.total_pruned += 1;
                        return input;
                    }
                    Some(ClampPrune::ToMin(c)) => {
                        self.reduction.clamp_to_min += 1;
                        self.reduction.total_pruned += 1;
                        return self.push(Node::Constant(c));
                    }
                    Some(ClampPrune::ToMax(c)) => {
                        self.reduction.clamp_to_max += 1;
                        self.reduction.total_pruned += 1;
                        return self.push(Node::Constant(c));
                    }
                    None => {}
                }
            }
            Node::Binary(kind @ (BinaryKind::Min | BinaryKind::Max), a, b) => {
                let (a, b, kind) = (*a, *b, *kind);
                let left = (self.min_v[a as usize], self.max_v[a as usize], self.may_nan[a as usize]);
                let right = (self.min_v[b as usize], self.max_v[b as usize], self.may_nan[b as usize]);
                match minmax_winner(kind, left, right) {
                    Some(MinMaxWinner::Left) => {
                        self.reduction.min_max_pruned += 1;
                        self.reduction.total_pruned += 1;
                        return a;
                    }
                    Some(MinMaxWinner::Right) => {
                        self.reduction.min_max_pruned += 1;
                        self.reduction.total_pruned += 1;
                        return b;
                    }
                    None => {}
                }
            }
            Node::BinaryConst(kind @ (BinaryKind::Min | BinaryKind::Max), other, c, value_is_left) => {
                let (other, c, kind, value_is_left) = (*other, *c, *kind, *value_is_left);
                let other_desc = (
                    self.min_v[other as usize],
                    self.max_v[other as usize],
                    self.may_nan[other as usize],
                );
                let (clo, chi) = sanitize_bounds(c, c);
                let const_desc = (clo, chi, c.is_nan());
                let (left, right) = if value_is_left {
                    (const_desc, other_desc)
                } else {
                    (other_desc, const_desc)
                };
                match minmax_winner(kind, left, right) {
                    Some(winner) => {
                        self.reduction.min_max_pruned += 1;
                        self.reduction.total_pruned += 1;
                        let const_wins = (value_is_left && winner == MinMaxWinner::Left)
                            || (!value_is_left && winner == MinMaxWinner::Right);
                        return if const_wins {
                            self.push(Node::Constant(c))
                        } else {
                            other
                        };
                    }
                    None => {}
                }
            }
            _ => {}
        }
        if let Some(key) = pure_node_key(&n) {
            if let Some(&existing) = self.cse.get(&key) {
                return existing;
            }
            let i = self.nodes.len() as u32;
            self.nodes.push(n);
            let (lo, hi, nan, dep) = self.analyze(i);
            self.min_v.push(lo);
            self.max_v.push(hi);
            self.may_nan.push(nan);
            self.deps.push(dep);
            self.cse.insert(key, i);
            return i;
        }
        let i = self.nodes.len() as u32;
        self.nodes.push(n);
        let (lo, hi, nan, dep) = self.analyze(i);
        self.min_v.push(lo);
        self.max_v.push(hi);
        self.may_nan.push(nan);
        self.deps.push(dep);
        i
    }

    #[inline]
    fn const_val(&self, idx: u32) -> Option<f32> {
        match self.nodes[idx as usize] {
            Node::Constant(v) => Some(v),
            _ => None,
        }
    }

    /// Graph-reduction counters recorded so far (also carried into the finished
    /// [`DensityFunction`]; see [`GraphReductionStats`]).
    pub fn reduction_stats(&self) -> GraphReductionStats {
        self.reduction
    }

    /// Bounds / may-be-NaN / axis-dependency analysis for the node just inserted at
    /// `idx`. Children always have smaller indices (post-order compilation), so their
    /// analysis is already recorded in the parallel vectors. Bounds are sanitized and
    /// widened before storage.
    fn analyze(&self, idx: u32) -> (f32, f32, bool, u8) {
        let node = &self.nodes[idx as usize];
        let (lo, hi) = match node {
            Node::Spline(s) => spline_bounds(s, &self.min_v, &self.max_v),
            Node::Pow { base, exponent } => self.pow_bounds(*base, *exponent),
            _ => node_bounds(node, &self.min_v, &self.max_v, &self.noises, &self.blended),
        };
        let (lo, hi) = sanitize_bounds(lo, hi);
        let (lo, hi) = widen_bounds(lo, hi);
        (lo, hi, self.node_may_nan(node), self.node_deps(node))
    }

    /// Conservative `pow` bounds. Only a constant exponent is analyzable without
    /// over-claiming (two-variable `pow` ranges and negative-base fractional powers are
    /// not interval-monotone); anything else is the full range.
    fn pow_bounds(&self, base: u32, exponent: u32) -> (f32, f32) {
        let inf = f32::INFINITY;
        let e = match self.const_val(exponent) {
            Some(e) => e,
            None => return (-inf, inf),
        };
        if e == 0.0 {
            return (1.0, 1.0);
        }
        if !e.is_finite() {
            return (-inf, inf);
        }
        let blo = self.min_v[base as usize];
        let bhi = self.max_v[base as usize];
        if e == 1.0 {
            return (blo, bhi);
        }
        let endpoint = |b: f32| (b as f64).powf(e as f64) as f32;
        if e.fract() == 0.0 && e.abs() <= 1024.0 {
            if e < 0.0 && blo <= 0.0 && 0.0 <= bhi {
                return (-inf, inf);
            }
            let p_lo = endpoint(blo);
            let p_hi = endpoint(bhi);
            let (lo, hi) = if e < 0.0 {
                (p_lo.min(p_hi), p_lo.max(p_hi))
            } else if (e as i64) % 2 == 0 {
                let lo = if blo <= 0.0 && 0.0 <= bhi { 0.0 } else { p_lo.min(p_hi) };
                (lo, p_lo.max(p_hi))
            } else {
                (p_lo.min(p_hi), p_lo.max(p_hi))
            };
            (lo, hi)
        } else {
            if blo < 0.0 {
                return (-inf, inf);
            }
            let p_lo = endpoint(blo);
            let p_hi = endpoint(bhi);
            (p_lo.min(p_hi), p_lo.max(p_hi))
        }
    }

    /// Whether evaluating `node` can produce NaN for some context. Conservative
    /// over-approximation driven by the children's may-NaN flags and bounds; this is what
    /// licenses (or blocks) in-range `range_choice` and constant `clamp`/`min` pruning —
    /// finite bounds alone do not exclude NaN (e.g. `sqrt` of a negative).
    fn node_may_nan(&self, node: &Node) -> bool {
        let desc = |i: u32| {
            (
                self.min_v[i as usize],
                self.max_v[i as usize],
                self.may_nan[i as usize],
            )
        };
        match node {
            Node::Constant(c) => c.is_nan(),
            Node::Unary(kind, input) => match kind {
                UnaryKind::Log | UnaryKind::Sign => false,
                UnaryKind::Sqrt => {
                    let (lo, _, nan) = desc(*input);
                    nan || lo < 0.0
                }
                _ => desc(*input).2,
            },
            Node::Binary(kind, a, b) => binary_may_nan(*kind, desc(*a), desc(*b)),
            Node::BinaryConst(kind, other, c, value_is_left) => {
                let (clo, chi) = sanitize_bounds(*c, *c);
                let const_desc = (clo, chi, c.is_nan());
                let other_desc = desc(*other);
                let (left, right) = if *value_is_left {
                    (const_desc, other_desc)
                } else {
                    (other_desc, const_desc)
                };
                binary_may_nan(*kind, left, right)
            }
            Node::Clamp { input, .. } => desc(*input).2,
            Node::Round { input, multiple, .. } => {
                let m = desc(*multiple);
                desc(*input).2 || m.2 || m.0 == f32::NEG_INFINITY || m.1 == f32::INFINITY
            }
            Node::Pow { base, exponent } => {
                if matches!(self.const_val(*exponent), Some(c) if c == 0.0) {
                    false
                } else {
                    let b = desc(*base);
                    let e = desc(*exponent);
                    b.2 || e.2 || b.0 < 0.0
                }
            }
            Node::Lerp { alpha, first, second } => {
                let a = desc(*alpha);
                let f = desc(*first);
                let s = desc(*second);
                // `a == 0.0` returns `first` and `a == 1.0` returns `second` untouched
                // (`LerpFunction`); every other alpha takes the
                // `first + a * (second - first)` path, where any infinite `first`
                // NaNs: `inf - inf` when `second` overflows the subtraction, else
                // `inf + a * -inf`. Widened bounds can't prove alpha is confined to
                // {0, 1}, so interior alpha is always conservatively reachable.
                a.2 || f.2 || s.2 || desc_unbounded(f) || desc_unbounded(a)
            }
            Node::Gradient {
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
                ..
            } => {
                let range = *to_coordinate as i64 - *from_coordinate as i64;
                let factor = (*to_value - *from_value) / range as f32;
                from_value.is_nan()
                    || to_value.is_nan()
                    || !from_value.is_finite()
                    || !to_value.is_finite()
                    || range == 0
                    || !factor.is_finite()
            }
            Node::Slice { input, .. } => desc(*input).2,
            Node::Noise {
                xz_scale,
                y_scale,
                shift_x,
                shift_z,
                ..
            } => {
                // `coord * scale + shift` reaching ±inf (or `0 * inf` → NaN) feeds
                // the noise stack's `wrap`, whose `inf - inf` produces NaN. Covers
                // non-finite scales, finite scales so large an `i32` block
                // coordinate overflows the f64 product, and may-NaN or unbounded
                // (±inf) shift values.
                let coord_inf = |scale: f64| {
                    !scale.is_finite() || !(i32::MAX as f64 * scale.abs()).is_finite()
                };
                let bad_shift = |s: u32| {
                    self.may_nan[s as usize]
                        || !self.min_v[s as usize].is_finite()
                        || !self.max_v[s as usize].is_finite()
                };
                coord_inf(*xz_scale)
                    || coord_inf(*y_scale)
                    || shift_x.is_some_and(|s| bad_shift(s))
                    || shift_z.is_some_and(|s| bad_shift(s))
            }
            Node::Shift { .. } | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => false,
            Node::Beardifier | Node::BlendDensity(_) => true,
            Node::FindTopSurface { .. } | Node::DistanceToPoint { .. } => false,
            Node::RangeChoice {
                when_in_range,
                when_out_of_range,
                ..
            } => desc(*when_in_range).2 || desc(*when_out_of_range).2,
            Node::IntervalSelect { functions, .. } => {
                functions.iter().any(|&f| self.may_nan[f as usize])
            }
            Node::Spline(s) => spline_may_nan(s, &self.may_nan, &self.min_v, &self.max_v),
            Node::Cache(input) => desc(*input).2,
            Node::Interpolated { input, .. } => {
                let d = desc(*input);
                d.2 || !d.0.is_finite() || !d.1.is_finite() || d.0.abs().max(d.1.abs()) > f32::MAX * 0.25
            }
            Node::OldBlendedNoise(i) => {
                let b = &self.blended[*i as usize].0;
                // `0 * inf` / `inf * 0` scale products and `x / 0` factors make the
                // sampled coordinates (and any fbm layer frequency) NaN/inf, so
                // conservatively mark the node may-NaN rather than checking scales
                // alone.
                !(b.xz_scale.is_finite()
                    && b.y_scale.is_finite()
                    && b.xz_factor.is_finite()
                    && b.y_factor.is_finite()
                    && b.smear_scale_multiplier.is_finite()
                    && b.xz_factor != 0.0
                    && b.y_factor != 0.0
                    && b.xz_multiplier().is_finite()
                    && b.y_multiplier().is_finite())
            }
        }
    }

    /// Axis-dependency bitmask for `node` from its children's recorded masks. Sound:
    /// a clear bit means the coordinate provably cannot be observed (`gradient` reads one
    /// axis; `slice` fixes one; `noise`/`shift` read only their scaled coordinates and
    /// shift subgraphs; `spline` reads its coordinate subgraphs — after trimming, only
    /// the surviving headers').
    fn node_deps(&self, node: &Node) -> u8 {
        let dep = |i: u32| self.deps[i as usize];
        match node {
            Node::Constant(_) => 0,
            // `Blender.OutputBuffer.getAlpha/getOffset` (`Blender`): both read
            // only the block column `(x, z)` of the chunk's blend samples.
            Node::BlendAlpha | Node::BlendOffset => DEP_X | DEP_Z,
            Node::EndIsland(_) => DEP_X | DEP_Z,
            Node::Gradient { axis, .. } => axis_bit(*axis),
            Node::Slice { axis, input, .. } => dep(*input) & !axis_bit(*axis),
            Node::Unary(_, a)
            | Node::BinaryConst(_, a, _, _)
            | Node::Clamp { input: a, .. }
            | Node::Cache(a) => dep(*a),
            Node::Binary(_, a, b) | Node::Pow { base: a, exponent: b } => dep(*a) | dep(*b),
            Node::Round { input: a, multiple: b, .. } => dep(*a) | dep(*b),
            Node::Lerp { alpha, first, second } => dep(*alpha) | dep(*first) | dep(*second),
            Node::Noise {
                xz_scale,
                y_scale,
                shift_x,
                shift_z,
                ..
            } => {
                let mut d = 0u8;
                if *xz_scale != 0.0 {
                    d |= DEP_X | DEP_Z;
                }
                if *y_scale != 0.0 {
                    d |= DEP_Y;
                }
                if let Some(s) = shift_x {
                    d |= dep(*s);
                }
                if let Some(s) = shift_z {
                    d |= dep(*s);
                }
                d
            }
            Node::Shift { kind, .. } => match kind {
                ShiftKind::Shift => DEP_ALL,
                ShiftKind::ShiftA | ShiftKind::ShiftB => DEP_X | DEP_Z,
            },
            Node::Beardifier
            | Node::BlendDensity(_)
            | Node::Interpolated { .. }
            | Node::FindTopSurface { .. }
            | Node::OldBlendedNoise(_)
            | Node::DistanceToPoint { .. } => DEP_ALL,
            Node::RangeChoice {
                input,
                when_in_range,
                when_out_of_range,
                ..
            } => dep(*input) | dep(*when_in_range) | dep(*when_out_of_range),
            Node::IntervalSelect { input, functions, .. } => {
                let mut d = dep(*input);
                for &f in functions {
                    d |= dep(f);
                }
                d
            }
            Node::Spline(s) => {
                let mut d = 0u8;
                for h in s.headers.iter() {
                    d |= dep(h.coordinate);
                }
                d
            }
        }
    }

    /// Push a spline with safe optimizations: drop points whose segments the coordinate's
    /// bounds prove unreachable, then fold to a constant when the (possibly trimmed)
    /// spline provably always returns the same bits.
    fn push_spline_optimized(&mut self, spline: FlatSpline) -> u32 {
        let ranges = spline_keep_ranges(&spline, &self.min_v, &self.max_v, &self.may_nan);
        let trimmed_any = ranges
            .iter()
            .enumerate()
            .any(|(i, &(f, l))| f != 0 || (spline.headers[i].len > 0 && l + 1 != spline.headers[i].len as u32));
        let eff_owned: Option<FlatSpline> = if trimmed_any {
            let orig_points: u32 = spline.headers.iter().map(|h| h.len as u32).sum();
            let t = trim_spline(&spline, &ranges);
            let kept_points: u32 = t.headers.iter().map(|h| h.len as u32).sum();
            self.reduction.spline_points_dropped += orig_points - kept_points;
            self.reduction.total_pruned += 1;
            Some(t)
        } else {
            None
        };
        let eff: &FlatSpline = eff_owned.as_ref().unwrap_or(&spline);
        if let Some(bits) = spline_constant_bits(eff, 0, 0) {
            self.reduction.spline_constant_folded += 1;
            self.reduction.total_pruned += 1;
            return self.push(Node::Constant(f32::from_bits(bits)));
        }
        match eff_owned {
            Some(t) => self.push(Node::Spline(t)),
            None => self.push(Node::Spline(spline)),
        }
    }

    pub fn finish(self, root: u32) -> DensityFunction {
        // Bounds, may-NaN flags and dependency masks were computed incrementally in
        // `push` (children always precede parents), so finishing is a plain move.
        DensityFunction {
            nodes: self.nodes.into(),
            root,
            noises: self.noises.into(),
            blended: self.blended.into(),
            islands: self.islands.into(),
            min_v: self.min_v.into(),
            max_v: self.max_v.into(),
            may_nan: self.may_nan.into(),
            deps: self.deps.into(),
            reduction_stats: self.reduction,
            beardifier: None,
            #[cfg(feature = "vanilla-aot")]
            aot_ore_vein: None,
        }
    }

    /// `DensityFunctions.DIRECT_CODEC` is `either(NOISE_VALUE_CODEC, full)`, so
    /// a bare number is a `constant` (`DensityFunctions`).
    pub fn compile_value(&mut self, v: &Value) -> u32 {
        if let Some(n) = v.as_f64() {
            return self.push(Node::Constant(n as f32));
        }
        if let Some(s) = v.as_str() {
            return self.compile_named(&canon(s));
        }
        let obj = v
            .as_object()
            .unwrap_or_else(|| panic!("bad density json: {v}"));
        if let Some(t) = obj.get("type").and_then(|t| t.as_str()) {
            return self.compile_typed(ty_name(t), v);
        }
        panic!("density object missing type: {v}");
    }

    pub fn compile_named(&mut self, name: &str) -> u32 {
        if let Some(&idx) = self.named.get(name) {
            return idx;
        }
        let json = self
            .density_json
            .get(name)
            .unwrap_or_else(|| panic!("unknown density function {name}"))
            .clone();
        let idx = self.compile_value(&json);
        self.named.insert(name.to_string(), idx);
        idx
    }

    fn compile_typed(&mut self, ty: &str, v: &Value) -> u32 {
        match ty {
            "constant" => self.push(Node::Constant(v["value"].as_f64().unwrap() as f32)),
            "abs" => self.unary(UnaryKind::Abs, v),
            "square" => self.unary(UnaryKind::Square, v),
            "cube" => self.unary(UnaryKind::Cube, v),
            "sqrt" => self.unary(UnaryKind::Sqrt, v),
            "half_negative" => self.unary(UnaryKind::HalfNegative, v),
            "quarter_negative" => self.unary(UnaryKind::QuarterNegative, v),
            "reciprocal" => self.unary(UnaryKind::Reciprocal, v),
            "negate" => self.unary(UnaryKind::Negate, v),
            "squeeze" => self.unary(UnaryKind::Squeeze, v),
            "log" => self.unary(UnaryKind::Log, v),
            "sign" => self.unary(UnaryKind::Sign, v),
            "add" => self.binary(BinaryKind::Add, v),
            "sub" => self.binary(BinaryKind::Sub, v),
            "mul" => self.binary(BinaryKind::Mul, v),
            "div" => self.binary(BinaryKind::Div, v),
            "min" => self.binary(BinaryKind::Min, v),
            "max" => self.binary(BinaryKind::Max, v),
            "clamp" => {
                let input = self.compile_value(&v["input"]);
                let min = v["min"].as_f64().unwrap() as f32;
                let max = v["max"].as_f64().unwrap() as f32;
                if let Some(val) = self.const_val(input) {
                    return self.push(Node::Constant(mth::clamp_f32(val, min, max)));
                }
                self.push(Node::Clamp { input, min, max })
            }
            "floor" => self.round(RoundKind::Floor, v),
            "round" => self.round(RoundKind::Round, v),
            "ceil" => self.round(RoundKind::Ceil, v),
            "truncate" => self.round(RoundKind::Truncate, v),
            "pow" => {
                let base = self.compile_value(&v["base"]);
                let exponent = self.compile_value(&v["exponent"]);
                self.push(Node::Pow { base, exponent })
            }
            "lerp" => {
                let alpha = self.compile_value(&v["alpha"]);
                let first = self.compile_value(&v["first"]);
                let second = self.compile_value(&v["second"]);
                if let Some(a) = self.const_val(alpha) {
                    if a == 0.0 {
                        return first;
                    }
                    if a == 1.0 {
                        return second;
                    }
                    if let (Some(f), Some(s)) = (self.const_val(first), self.const_val(second)) {
                        return self.push(Node::Constant(mth::lerp_f32(a, f, s)));
                    }
                }
                self.push(Node::Lerp {
                    alpha,
                    first,
                    second,
                })
            }
            "gradient" => self.push(Node::Gradient {
                axis: Axis::from_name(v["axis"].as_str().unwrap()),
                tiling: match v.get("tiling").and_then(|t| t.as_str()) {
                    None | Some("clamp_to_edge") => TilingMode::ClampToEdge,
                    Some("repeat") => TilingMode::Repeat,
                    Some("mirrored_repeat") => TilingMode::MirroredRepeat,
                    Some(other) => panic!("unknown tiling mode {other}"),
                },
                from_coordinate: v["from_coordinate"].as_i64().unwrap() as i32,
                to_coordinate: v["to_coordinate"].as_i64().unwrap() as i32,
                from_value: v["from_value"].as_f64().unwrap() as f32,
                to_value: v["to_value"].as_f64().unwrap() as f32,
            }),
            "slice" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Slice {
                    axis: Axis::from_name(v["axis"].as_str().unwrap()),
                    coordinate: v["coordinate"].as_i64().unwrap() as i32,
                    input,
                })
            }
            "interpolated" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: v["cell_size_xz"].as_i64().unwrap() as i32,
                    cell_size_y: v["cell_size_y"].as_i64().unwrap() as i32,
                })
            }
            "upscale" => {
                let input = self.compile_value(&v["input"]);
                let cx = v["x"]["cell_size"].as_i64().unwrap() as i32;
                let cy = v["y"]["cell_size"].as_i64().unwrap() as i32;
                let cz = v["z"]["cell_size"].as_i64().unwrap() as i32;
                assert_eq!(cx, cz, "asymmetric upscale x/z cell_size unsupported yet");
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: cx,
                    cell_size_y: cy,
                })
            }
            "cache" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Cache(input))
            }
            "blend_alpha" => self.push(Node::BlendAlpha),
            "blend_offset" => self.push(Node::BlendOffset),
            "blend_density" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::BlendDensity(input))
            }
            "beardifier" => self.push(Node::Beardifier),
            "noise" => {
                let noise = self.instantiate_noise(&v["noise"]);
                let xz_scale = v["xz_scale"].as_f64().unwrap();
                let y_scale = v["y_scale"].as_f64().unwrap();
                let shift_x = self.optional_shift(v.get("shift_x"));
                let shift_z = self.optional_shift(v.get("shift_z"));
                self.push(Node::Noise {
                    noise,
                    xz_scale,
                    y_scale,
                    shift_x,
                    shift_z,
                })
            }
            "shift" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::Shift,
                    noise,
                })
            }
            "shift_a" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::ShiftA,
                    noise,
                })
            }
            "shift_b" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::ShiftB,
                    noise,
                })
            }
            "interval_select" => {
                let input = self.compile_value(&v["input"]);
                let thresholds = v["thresholds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_f64().unwrap() as f32)
                    .collect();
                let functions = v["functions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| self.compile_value(f))
                    .collect();
                self.push(Node::IntervalSelect {
                    input,
                    thresholds,
                    functions,
                })
            }
            "range_choice" => {
                let input = self.compile_value(&v["input"]);
                let when_in_range = self.compile_value(&v["when_in_range"]);
                let when_out_of_range = self.compile_value(&v["when_out_of_range"]);
                let min_inclusive = v["min_inclusive"].as_f64().unwrap() as f32;
                let max_exclusive = v["max_exclusive"].as_f64().unwrap() as f32;
                if let Some(val) = self.const_val(input) {
                    return if val >= min_inclusive && val < max_exclusive {
                        when_in_range
                    } else {
                        when_out_of_range
                    };
                }
                self.push(Node::RangeChoice {
                    input,
                    min_inclusive,
                    max_exclusive,
                    when_in_range,
                    when_out_of_range,
                })
            }
            "spline" => {
                let spline = self.compile_flat_spline(&v["spline"]);
                self.push_spline_optimized(spline)
            }
            "old_blended_noise" => {
                let blended = BlendedNoise::from_json(v);
                // `CompileContext.createRandom(NOISE_SEED)`
                // (`BlendedNoise`, `RandomState`):
                //   `useLegacyRandom && seed.equals(BlendedNoise.NOISE_SEED)
                //      ? new LegacyRandomSource(seed + 0)
                //      : this.random.fromHashOf(seed)`
                // `NOISE_SEED` is `Identifier.withDefaultNamespace("terrain")`
                // (`BlendedNoise`), so only the *legacy* source takes
                // the seed-offset path and only for that exact id.
                let mut terrain = if self.use_legacy {
                    RandomSource::create(self.seed)
                } else {
                    self.positional.from_hash_of_id("minecraft:terrain")
                };
                let fbm = if self.turbo_noise {
                    blended.create_fbm_set_turbo(&mut terrain)
                } else {
                    blended.create_fbm_set(&mut terrain)
                };
                let i = self.blended.len() as u32;
                self.blended.push((blended, fbm));
                self.push(Node::OldBlendedNoise(i))
            }
            "end_outer_islands" => {
                // `CompileContext.createEndIslandRandom` + `EndIslandFunction
                // .compileSampler` (`RandomState`,
                // `EndIslandFunction`).
                let mut island_random = mc_random::LegacyRandomSource::new(self.seed);
                island_random.consume_count(17292);
                let island = SimplexNoise::with_offset(&mut RandomSource::Legacy(island_random), true);
                let i = self.islands.len() as u32;
                self.islands.push(island);
                self.push(Node::EndIsland(i))
            }
            "find_top_surface" => {
                let density = self.compile_value(&v["density"]);
                let upper_bound = self.compile_value(&v["upper_bound"]);
                self.push(Node::FindTopSurface {
                    density,
                    upper_bound,
                    lower_bound: v["lower_bound"].as_i64().unwrap() as i32,
                    cell_height: v["cell_height"].as_i64().unwrap() as i32,
                })
            }
            "distance_to_point" => {
                let point = &v["point"];
                self.push(Node::DistanceToPoint {
                    x: point[0].as_i64().unwrap() as i32,
                    y: point[1].as_i64().unwrap() as i32,
                    z: point[2].as_i64().unwrap() as i32,
                    metric: DistanceMetric::from_name(v["metric"].as_str().unwrap()),
                })
            }
            other => panic!("unknown density type {other}"),
        }
    }

    /// `NoiseFunction.CODEC`'s optional `shift_x`/`shift_z`
    /// (`NoiseFunction`); a `zero` reference compiles away
    /// (`NoiseFunction`).
    fn optional_shift(&mut self, v: Option<&Value>) -> Option<u32> {
        let v = v?;
        if is_zero_reference(v) {
            return None;
        }
        let idx = self.compile_value(v);
        match self.nodes[idx as usize] {
            Node::Constant(c) if c == 0.0 => None,
            _ => Some(idx),
        }
    }

    fn unary(&mut self, kind: UnaryKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        if let Some(val) = self.const_val(input) {
            return self.push(Node::Constant(kind.apply(val)));
        }
        self.push(Node::Unary(kind, input))
    }

    /// `BinaryFunction.compileSampler`'s constant folds
    /// (`BinaryFunction`), plus bit-exact constant folding for named/folded constants.
    fn binary(&mut self, kind: BinaryKind, v: &Value) -> u32 {
        let left_v = &v["left"];
        let right_v = &v["right"];
        let left_const = left_v.as_f64();
        let right_const = right_v.as_f64();
        match (left_const, right_const) {
            (Some(c), _) => {
                let c = c as f32;
                let other = self.compile_value(right_v);
                if let Some(r) = self.const_val(other) {
                    return self.push(Node::Constant(binary(kind, c, || r)));
                }
                self.push(Node::BinaryConst(kind, other, c, true))
            }
            (None, Some(c)) => {
                let c = c as f32;
                let other = self.compile_value(left_v);
                // A constant divisor folds to a multiply by the reciprocal
                // (`BinaryFunction`). Guard against a non-finite reciprocal
                // (`c` denormal or `0`): the `l / c` form cannot be represented
                // by the `Mul`-const node, so keeping `Div` is the conservative
                // result; the evaluator's `l == 0` short-circuit still applies.
                if kind == BinaryKind::Div && (1.0 / c).is_finite() {
                    let recip = 1.0 / c;
                    if let Some(l) = self.const_val(other) {
                        return self.push(Node::Constant(binary(BinaryKind::Mul, l, || recip)));
                    }
                    return self.push(Node::BinaryConst(BinaryKind::Mul, other, recip, false));
                }
                if let Some(l) = self.const_val(other) {
                    return self.push(Node::Constant(binary(kind, l, || c)));
                }
                self.push(Node::BinaryConst(kind, other, c, false))
            }
            (None, None) => {
                let a = self.compile_value(left_v);
                let b = self.compile_value(right_v);
                match (self.const_val(a), self.const_val(b)) {
                    (Some(av), Some(bv)) => self.push(Node::Constant(binary(kind, av, || bv))),
                    (Some(av), None)
                        if matches!(
                            kind,
                            BinaryKind::Add | BinaryKind::Sub | BinaryKind::Mul | BinaryKind::Div
                        ) =>
                    {
                        self.push(Node::BinaryConst(kind, b, av, true))
                    }
                    (None, Some(bv))
                        if matches!(
                            kind,
                            BinaryKind::Add | BinaryKind::Sub | BinaryKind::Mul | BinaryKind::Div
                        ) =>
                    {
                        self.push(Node::BinaryConst(kind, a, bv, false))
                    }
                    _ => self.push(Node::Binary(kind, a, b)),
                }
            }
        }
    }

    fn round(&mut self, kind: RoundKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        let multiple = self.compile_value(&v["multiple"]);
        self.push(Node::Round {
            kind,
            input,
            multiple,
        })
    }

    fn compile_flat_spline(&mut self, v: &Value) -> FlatSpline {
        let mut headers = Vec::new();
        let mut locations = Vec::new();
        let mut derivatives = Vec::new();
        let mut values = Vec::new();
        self.compile_flat_spline_into(v, &mut headers, &mut locations, &mut derivatives, &mut values);
        FlatSpline {
            headers: headers.into_boxed_slice(),
            locations: locations.into_boxed_slice(),
            derivatives: derivatives.into_boxed_slice(),
            values: values.into_boxed_slice(),
        }
    }

    fn compile_flat_spline_into(
        &mut self,
        v: &Value,
        headers: &mut Vec<FlatSplineHeader>,
        locations: &mut Vec<f32>,
        derivatives: &mut Vec<f32>,
        values: &mut Vec<FlatSplineVal>,
    ) -> u32 {
        let coord = self.compile_value(&v["coordinate"]);
        let points = v["points"].as_array().unwrap();
        let hdr_idx = headers.len() as u32;
        let off = locations.len() as u32;
        let len = points.len();
        headers.push(FlatSplineHeader {
            coordinate: coord,
            offset: off,
            len: len as u16,
        });
        locations.reserve(len);
        derivatives.reserve(len);
        values.reserve(len);
        // Reserve contiguous slots for this spline's points BEFORE recursing into sub-splines
        // so `[off..off + len]` stays contiguous for binary search.
        let base_idx = values.len();
        for p in points {
            locations.push(p["location"].as_f64().unwrap() as f32);
            derivatives.push(p["derivative"].as_f64().unwrap() as f32);
            values.push(FlatSplineVal::Constant(0.0));
        }
        for (k, p) in points.iter().enumerate() {
            let value = &p["value"];
            if value.is_object() && value.get("coordinate").is_some() {
                let sub = self.compile_flat_spline_into(value, headers, locations, derivatives, values);
                values[base_idx + k] = FlatSplineVal::SubSpline(sub);
            } else {
                values[base_idx + k] = FlatSplineVal::Constant(value.as_f64().unwrap() as f32);
            }
        }
        hdr_idx
    }

    /// `DensityFunction.CompileContext.createNoiseSampler`
    /// (`RandomState`): the two legacy nether channels use
    /// `createForLegacyNetherBiome`, everything else the shared `Noise`.
    fn instantiate_noise(&mut self, v: &Value) -> u32 {
        let id = if let Some(s) = v.as_str() {
            canon(s)
        } else {
            panic!("inline noise parameters are not used in vanilla worldgen json: {v}")
        };
        if let Some(&idx) = self.noise_by_id.get(&id) {
            return idx;
        }
        let params = self
            .noise_params
            .get(&id)
            .unwrap_or_else(|| panic!("unknown noise {id}"))
            .clone();
        let normal = NormalNoise::new(params);
        let noise = if id == "minecraft:nether/temperature" {
            normal.create_for_legacy_nether_biome(&mut RandomSource::create(self.seed))
        } else if id == "minecraft:nether/vegetation" {
            normal.create_for_legacy_nether_biome(&mut RandomSource::create(
                self.seed.wrapping_add(1),
            ))
        } else if self.turbo_noise {
            normal.create_turbo(&mut self.positional.from_hash_of_id(&id))
        } else {
            normal.create(&mut self.positional.from_hash_of_id(&id))
        };
        let idx = self.noises.len() as u32;
        self.noises.push(noise);
        self.noise_by_id.insert(id, idx);
        idx
    }
}

/// A JSON value that is the `minecraft:zero` density function reference or the
/// literal `0`.
fn is_zero_reference(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.strip_prefix("minecraft:").unwrap_or(s) == "zero",
        _ => false,
    }
}

/// Whether a binary operation can produce NaN from operands with the given
/// `(lo, hi, may_be_nan)` bounds, following the evaluator's exact short-circuits:
/// `mul`/`div` return `+0.0` when the left operand is `±0` without touching the right,
/// and Rust `f32::min`/`max` swallow a single NaN operand (NaN only if both are NaN).
fn binary_may_nan(kind: BinaryKind, left: (f32, f32, bool), right: (f32, f32, bool)) -> bool {
    let contains_zero = |b: (f32, f32, bool)| b.0 <= 0.0 && 0.0 <= b.1;
    let definite_zero = |b: (f32, f32, bool)| !b.2 && b.0 == 0.0 && b.1 == 0.0;
    let unbounded = desc_unbounded;
    match kind {
        BinaryKind::Add => {
            left.2
                || right.2
                || (left.1 == f32::INFINITY && right.0 == f32::NEG_INFINITY)
                || (left.0 == f32::NEG_INFINITY && right.1 == f32::INFINITY)
        }
        BinaryKind::Sub => {
            left.2
                || right.2
                || (left.1 == f32::INFINITY && right.1 == f32::INFINITY)
                || (left.0 == f32::NEG_INFINITY && right.0 == f32::NEG_INFINITY)
        }
        BinaryKind::Mul => {
            !definite_zero(left) && (left.2 || right.2 || (unbounded(left) && contains_zero(right)))
        }
        // `x / 0` yields ±inf, not NaN, and `0 / 0` never reaches the division
        // (the evaluator returns +0 for a zero left operand) — the only non-flag
        // NaN is `±inf / ±inf`.
        BinaryKind::Div => {
            !definite_zero(left) && (left.2 || right.2 || (unbounded(left) && unbounded(right)))
        }
        BinaryKind::Min | BinaryKind::Max => left.2 && right.2,
    }
}

/// Conservative spline bounds by f64 interval arithmetic over the Hermite evaluation
/// (the old constants-only hull ignored derivatives, extrapolation rays and Hermite
/// overshoot). The result is widened by a magnitude-scaled term covering f32 rounding in
/// the runtime evaluation, and is the full range whenever anything is non-finite,
/// unsorted, or extreme enough for f32 intermediates to overflow.
fn spline_bounds(s: &FlatSpline, min_v: &[f32], max_v: &[f32]) -> (f32, f32) {
    let (lo, hi, mag) = spline_header_bounds(s, 0, min_v, max_v, 0);
    if !mag.is_finite() || mag > f32::MAX as f64 * 0.25 {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }
    let extra = mag * 2f64.powi(-16);
    ((lo - extra) as f32, (hi + extra) as f32)
}

type SplineIv = (f64, f64);
const IV_FULL: SplineIv = (f64::NEG_INFINITY, f64::INFINITY);

fn iv_add(a: SplineIv, b: SplineIv) -> SplineIv {
    (a.0 + b.0, a.1 + b.1)
}

fn iv_sub(a: SplineIv, b: SplineIv) -> SplineIv {
    (a.0 - b.1, a.1 - b.0)
}

fn iv_mul(a: SplineIv, b: SplineIv) -> SplineIv {
    let ps = [a.0 * b.0, a.0 * b.1, a.1 * b.0, a.1 * b.1];
    if ps.iter().any(|p| p.is_nan()) {
        IV_FULL
    } else {
        (
            ps.iter().copied().fold(f64::INFINITY, f64::min),
            ps.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )
    }
}

fn iv_scale(a: SplineIv, k: f64) -> SplineIv {
    if k.is_nan() {
        IV_FULL
    } else if k >= 0.0 {
        (a.0 * k, a.1 * k)
    } else {
        (a.1 * k, a.0 * k)
    }
}

/// f64 interval bounds `(lo, hi, max intermediate magnitude)` for one spline header,
/// recursing into sub-splines for point values. Dependency between `t` and the point
/// values is ignored (intervals are independent), which only widens the result.
fn spline_header_bounds(
    s: &FlatSpline,
    hdr_idx: u32,
    min_v: &[f32],
    max_v: &[f32],
    depth: u32,
) -> (f64, f64, f64) {
    if depth > 256 || (hdr_idx as usize) >= s.headers.len() {
        return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
    }
    let hdr = &s.headers[hdr_idx as usize];
    let off = hdr.offset as usize;
    let len = hdr.len as usize;
    if len == 0 || off + len > s.locations.len() {
        return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
    }
    let locs = &s.locations[off..off + len];
    let ders = &s.derivatives[off..off + len];
    let vals = &s.values[off..off + len];
    let mut mag = 0.0f64;
    for &l in locs {
        if !l.is_finite() {
            return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
        }
        mag = mag.max(l.abs() as f64);
    }
    if locs.windows(2).any(|w| !(w[0] < w[1])) {
        return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
    }
    for &d in ders {
        if !d.is_finite() {
            return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
        }
        mag = mag.max(d.abs() as f64);
    }
    let coord = hdr.coordinate as usize;
    if coord >= min_v.len() {
        return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
    }
    let cc: SplineIv = (min_v[coord] as f64, max_v[coord] as f64);
    if cc.0.is_nan() || cc.1.is_nan() {
        return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
    }
    if cc.0.is_finite() {
        mag = mag.max(cc.0.abs());
    }
    if cc.1.is_finite() {
        mag = mag.max(cc.1.abs());
    }
    let mut pv: Vec<SplineIv> = Vec::with_capacity(len);
    for v in vals {
        match v {
            FlatSplineVal::Constant(c) => {
                if !c.is_finite() {
                    return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
                }
                mag = mag.max(c.abs() as f64);
                pv.push((*c as f64, *c as f64));
            }
            FlatSplineVal::SubSpline(sub) => {
                let (lo, hi, smag) = spline_header_bounds(s, *sub, min_v, max_v, depth + 1);
                if !smag.is_finite() {
                    return (IV_FULL.0, IV_FULL.1, f64::INFINITY);
                }
                mag = mag.max(smag);
                pv.push((lo, hi));
            }
        }
    }
    let mut acc: Option<SplineIv> = None;
    let hull = |seg: SplineIv, acc: &mut Option<SplineIv>| {
        *acc = Some(match *acc {
            None => seg,
            Some(a) => (a.0.min(seg.0), a.1.max(seg.1)),
        });
    };
    // Extrapolation rays below the first / above the last location.
    if cc.0 < locs[0] as f64 {
        let seg = if ders[0] == 0.0 {
            pv[0]
        } else {
            iv_add(pv[0], iv_scale((cc.0 - locs[0] as f64, 0.0), ders[0] as f64))
        };
        hull(seg, &mut acc);
    }
    if cc.1 >= locs[len - 1] as f64 {
        let seg = if ders[len - 1] == 0.0 {
            pv[len - 1]
        } else {
            iv_add(
                pv[len - 1],
                iv_scale((0.0, cc.1 - locs[len - 1] as f64), ders[len - 1] as f64),
            )
        };
        hull(seg, &mut acc);
    }
    for k in 0..len - 1 {
        let x1 = locs[k] as f64;
        let x2 = locs[k + 1] as f64;
        if !(x1 <= cc.1 && cc.0 < x2) {
            continue;
        }
        let dx = x2 - x1;
        let t0 = ((cc.0.max(x1) - x1) / dx).clamp(0.0, 1.0);
        let t1 = ((cc.1.min(x2) - x1) / dx).clamp(0.0, 1.0);
        let t: SplineIv = (t0.min(t1), t0.max(t1));
        let dy = iv_sub(pv[k + 1], pv[k]);
        let a = iv_sub((ders[k] as f64 * dx, ders[k] as f64 * dx), dy);
        let b = iv_add((-(ders[k + 1] as f64 * dx), -(ders[k + 1] as f64 * dx)), dy);
        mag = mag
            .max(a.0.abs())
            .max(a.1.abs())
            .max(b.0.abs())
            .max(b.1.abs())
            .max(dy.0.abs())
            .max(dy.1.abs());
        let lerpv = iv_add(pv[k], iv_mul(t, dy));
        let f0 = t.0 * (1.0 - t.0);
        let f1 = t.1 * (1.0 - t.1);
        let phi_hi = if t.0 <= 0.5 && 0.5 <= t.1 { 0.25 } else { f0.max(f1) };
        let phi: SplineIv = (f0.min(f1), phi_hi);
        let inner = iv_add(a, iv_mul(t, iv_sub(b, a)));
        let seg = iv_add(lerpv, iv_mul(phi, inner));
        hull(seg, &mut acc);
    }
    match acc {
        Some(a) if !a.0.is_nan() && !a.1.is_nan() => (a.0, a.1, mag),
        _ => (IV_FULL.0, IV_FULL.1, f64::INFINITY),
    }
}

/// Whether evaluating this spline can produce NaN. Conservative: any NaN-capable or
/// unbounded coordinate, any non-finite or extreme (>1e30) location/derivative/value,
/// unsorted locations, or an f32 intermediate that can overflow to infinity (which the
/// Hermite correction can turn into `0 * inf`).
fn spline_may_nan(s: &FlatSpline, may_nan: &[bool], min_v: &[f32], max_v: &[f32]) -> bool {
    for h in s.headers.iter() {
        let c = h.coordinate as usize;
        if may_nan[c] || !min_v[c].is_finite() || !max_v[c].is_finite() {
            return true;
        }
    }
    if s.locations.iter().any(|l| !l.is_finite() || l.abs() > 1e30) {
        return true;
    }
    if s.derivatives.iter().any(|d| !d.is_finite() || d.abs() > 1e30) {
        return true;
    }
    if s
        .values
        .iter()
        .any(|v| matches!(v, FlatSplineVal::Constant(c) if !c.is_finite() || c.abs() > 1e30))
    {
        return true;
    }
    for h in s.headers.iter() {
        let off = h.offset as usize;
        let len = h.len as usize;
        let locs = &s.locations[off..off + len];
        let ders = &s.derivatives[off..off + len];
        let vals = &s.values[off..off + len];
        if locs.windows(2).any(|w| !(w[0] < w[1])) {
            return true;
        }
        for k in 0..len.saturating_sub(1) {
            let dx = locs[k + 1] - locs[k];
            if !dx.is_finite() || !(ders[k] * dx).is_finite() || !(ders[k + 1] * dx).is_finite() {
                return true;
            }
            if let (FlatSplineVal::Constant(y1), FlatSplineVal::Constant(y2)) = (vals[k], vals[k + 1]) {
                if !(y2 - y1).is_finite() {
                    return true;
                }
            }
        }
    }
    false
}

/// Per-header inclusive point keep-ranges `(first, last)` for spline trimming: segments
/// that the coordinate's bounds prove unreachable are dropped. A NaN-capable coordinate
/// evaluates the *last* point (`binary_search` falls off the end), so suffix trimming is
/// disabled for it; prefix trimming still applies. Degenerate headers keep everything.
fn spline_keep_ranges(
    s: &FlatSpline,
    min_v: &[f32],
    max_v: &[f32],
    may_nan: &[bool],
) -> Vec<(u32, u32)> {
    s.headers
        .iter()
        .map(|h| {
            let off = h.offset as usize;
            let len = h.len as usize;
            if len <= 1 {
                return (0, len.saturating_sub(1) as u32);
            }
            let locs = &s.locations[off..off + len];
            if locs.iter().any(|l| !l.is_finite()) || locs.windows(2).any(|w| !(w[0] < w[1])) {
                return (0, (len - 1) as u32);
            }
            let c = h.coordinate as usize;
            let (clo, chi) = (min_v[c], max_v[c]);
            let coord_nan = may_nan[c];
            let mut first_seg: Option<usize> = None;
            let mut last_seg: Option<usize> = None;
            for k in 0..len - 1 {
                if locs[k] <= chi && clo < locs[k + 1] {
                    if first_seg.is_none() {
                        first_seg = Some(k);
                    }
                    last_seg = Some(k);
                }
            }
            match (first_seg, last_seg) {
                (Some(f), Some(l)) => {
                    let last = if coord_nan { (len - 1) as u32 } else { (l + 1) as u32 };
                    (f as u32, last)
                }
                _ => {
                    if coord_nan {
                        (0, (len - 1) as u32)
                    } else if chi < locs[0] {
                        (0, 0)
                    } else {
                        ((len - 1) as u32, (len - 1) as u32)
                    }
                }
            }
        })
        .collect()
}

/// Rebuild a spline keeping only the `(first, last)` point range of each header,
/// remapping sub-spline indices. Dropped headers become unreachable and are omitted.
fn trim_spline(s: &FlatSpline, ranges: &[(u32, u32)]) -> FlatSpline {
    fn rebuild(
        s: &FlatSpline,
        hdr_idx: u32,
        ranges: &[(u32, u32)],
        headers: &mut Vec<FlatSplineHeader>,
        locations: &mut Vec<f32>,
        derivatives: &mut Vec<f32>,
        values: &mut Vec<FlatSplineVal>,
    ) -> u32 {
        let hdr = &s.headers[hdr_idx as usize];
        let off = hdr.offset as usize;
        let len = hdr.len as usize;
        let (first, last) = ranges[hdr_idx as usize];
        let first = first as usize;
        let last = if len == 0 { 0 } else { (last as usize).min(len - 1) };
        let kept_len = if len == 0 { 0 } else { last + 1 - first };
        let new_idx = headers.len() as u32;
        headers.push(FlatSplineHeader {
            coordinate: hdr.coordinate,
            offset: locations.len() as u32,
            len: kept_len as u16,
        });
        if len > 0 {
            let base = values.len();
            for k in first..=last {
                locations.push(s.locations[off + k]);
                derivatives.push(s.derivatives[off + k]);
                values.push(FlatSplineVal::Constant(0.0));
            }
            for (i, k) in (first..=last).enumerate() {
                if let FlatSplineVal::SubSpline(sub) = s.values[off + k] {
                    let nsub = rebuild(s, sub, ranges, headers, locations, derivatives, values);
                    values[base + i] = FlatSplineVal::SubSpline(nsub);
                } else {
                    values[base + i] = s.values[off + k];
                }
            }
        }
        new_idx
    }
    let mut headers = Vec::new();
    let mut locations = Vec::new();
    let mut derivatives = Vec::new();
    let mut values = Vec::new();
    rebuild(s, 0, ranges, &mut headers, &mut locations, &mut derivatives, &mut values);
    FlatSpline {
        headers: headers.into_boxed_slice(),
        locations: locations.into_boxed_slice(),
        derivatives: derivatives.into_boxed_slice(),
        values: values.into_boxed_slice(),
    }
}

/// If this spline header provably always returns the same f32 bits, those bits. A
/// multi-point header needs the constant finite and non-zero (interior Hermite terms
/// like `lerp(t, C, C)` collapse `±0`/`inf` constants to a different value), every
/// derivative `±0`, and finite strictly-ascending locations whose f32 segment
/// widths are finite and positive (an infinite width makes `t`/`a` NaN in the
/// Hermite body even when every value agrees), so endpoint branches, interior
/// segments and the NaN-coordinate last-point branch all return exactly `C`. A
/// single point with finite location and derivative `±0` is returned for any
/// constant bits, since evaluation always takes an endpoint branch.
fn spline_constant_bits(s: &FlatSpline, hdr_idx: u32, depth: u32) -> Option<u32> {
    if depth > 256 {
        return None;
    }
    let hdr = s.headers.get(hdr_idx as usize)?;
    let off = hdr.offset as usize;
    let len = hdr.len as usize;
    if len == 0 {
        return None;
    }
    let locs = s.locations.get(off..off + len)?;
    if locs.iter().any(|l| !l.is_finite())
        || locs
            .windows(2)
            .any(|w| !(w[1] - w[0] > 0.0) || !(w[1] - w[0]).is_finite())
    {
        return None;
    }
    let mut result: Option<u32> = None;
    for k in 0..len {
        let bits = match s.values[off + k] {
            FlatSplineVal::Constant(c) => c.to_bits(),
            FlatSplineVal::SubSpline(sub) => spline_constant_bits(s, sub, depth + 1)?,
        };
        match result {
            None => result = Some(bits),
            Some(b) if b == bits => {}
            _ => return None,
        }
    }
    let bits = result?;
    if len == 1 {
        if s.derivatives[off] == 0.0 {
            Some(bits)
        } else {
            None
        }
    } else {
        let c = f32::from_bits(bits);
        if c.is_finite()
            && c != 0.0
            && s.derivatives[off..off + len].iter().all(|d| *d == 0.0)
        {
            Some(bits)
        } else {
            None
        }
    }
}

fn node_bounds(
    n: &Node,
    min_v: &[f32],
    max_v: &[f32],
    noises: &[NoiseStack],
    blended: &[(BlendedNoise, FbmSet)],
) -> (f32, f32) {
    let inf = f32::INFINITY;
    match n {
        Node::Constant(v) => (*v, *v),
        Node::Unary(kind, input) => {
            unary_bounds(*kind, min_v[*input as usize], max_v[*input as usize])
        }
        Node::Binary(kind, a, b) => binary_bounds(
            *kind,
            min_v[*a as usize],
            max_v[*a as usize],
            min_v[*b as usize],
            max_v[*b as usize],
        ),
        Node::BinaryConst(kind, other, c, value_is_left) => {
            if *value_is_left {
                binary_bounds(*kind, *c, *c, min_v[*other as usize], max_v[*other as usize])
            } else {
                binary_bounds(*kind, min_v[*other as usize], max_v[*other as usize], *c, *c)
            }
        }
        Node::Clamp { input, min, max } => {
            if min <= max {
                (
                    min_v[*input as usize].max(*min).min(*max),
                    max_v[*input as usize].max(*min).min(*max),
                )
            } else {
                // `clamp_f32` with `min > max` returns `min` or `max` for every input.
                (min.min(*max), min.max(*max))
            }
        }
        // `roundToInteger(input / multiple) * multiple` lies within one multiple (plus
        // f32 division/multiplication rounding) of the input — *not* within
        // `input * multiple`, so the product interval is unsound here. A multiple interval
        // straddling zero (or a quotient that can overflow f32) can also produce
        // infinities, hence the full range in those cases.
        Node::Round { input, multiple, .. } => {
            let (ilo, ihi) = (min_v[*input as usize], max_v[*input as usize]);
            let (mlo, mhi) = (min_v[*multiple as usize], max_v[*multiple as usize]);
            if !ilo.is_finite() || !ihi.is_finite() || !mlo.is_finite() || !mhi.is_finite() {
                (-inf, inf)
            } else {
                let mag_in = ilo.abs().max(ihi.abs()) as f64;
                let mag_m = mlo.abs().max(mhi.abs()) as f64;
                let min_abs_m = if mlo > 0.0 {
                    mlo as f64
                } else if mhi < 0.0 {
                    -mhi as f64
                } else {
                    0.0
                };
                if min_abs_m == 0.0 {
                    if mag_in == 0.0 { (ilo, ihi) } else { (-inf, inf) }
                } else if mag_in / min_abs_m > f32::MAX as f64 {
                    (-inf, inf)
                } else {
                    let mag = mag_in + 3.0 * mag_m;
                    (-(mag as f32), mag as f32)
                }
            }
        }
        // Two-variable `pow` has no sound endpoint formula (negative bases, fractional
        // exponents, poles at zero); `Compiler::pow_bounds` handles constant exponents
        // and everything else is the full range.
        Node::Pow { .. } => (-inf, inf),
        // `Interval.lerp` (`Interval`): the hull of the two branches — sound only while
        // alpha stays in `[0, 1]` (and then only with a magnitude widening, because the
        // f32 evaluation subtracts the branches first and can overflow — the lerp NaN
        // cases are tracked by `node_may_nan`, which treats such bounds as may-NaN).
        // Outside that, plain interval arithmetic on `first + alpha * (second - first)`.
        Node::Lerp { alpha, first, second } => {
            let (alo, ahi) = (min_v[*alpha as usize], max_v[*alpha as usize]);
            let (flo, fhi) = (min_v[*first as usize], max_v[*first as usize]);
            let (slo, shi) = (min_v[*second as usize], max_v[*second as usize]);
            if alo >= 0.0 && ahi <= 1.0 {
                let mag = flo.abs().max(fhi.abs()).max(slo.abs()).max(shi.abs()) as f64;
                if !mag.is_finite() || mag > f32::MAX as f64 * 0.25 {
                    (-inf, inf)
                } else {
                    let extra = mag * 2f64.powi(-18);
                    (
                        (flo.min(slo) as f64 - extra) as f32,
                        (fhi.max(shi) as f64 + extra) as f32,
                    )
                }
            } else {
                let prod = mul_bounds(alo, ahi, slo - fhi, shi - flo);
                binary_bounds(BinaryKind::Add, flo, fhi, prod.0, prod.1)
            }
        }
        // `Interval.encapsulating(fromValue, toValue)`
        // (`GradientFunction`).
        Node::Gradient {
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
            ..
        } => {
            let range = *to_coordinate as i64 - *from_coordinate as i64;
            let diff = to_value - from_value;
            if range == 0
                || !from_value.is_finite()
                || !to_value.is_finite()
                || !diff.is_finite()
                || diff.abs() > f32::MAX * 0.5
            {
                (-inf, inf)
            } else {
                (from_value.min(*to_value), from_value.max(*to_value))
            }
        }
        Node::Slice { input, .. } => (min_v[*input as usize], max_v[*input as usize]),
        Node::Noise { noise, .. } => {
            let m = noises[*noise as usize].range_max();
            (-m, m)
        }
        // `Interval.mul(noise.range, 4)` (`ShiftNoiseFunction`).
        Node::Shift { noise, .. } => {
            let m = noises[*noise as usize].range_max() * 4.0;
            (-m, m)
        }
        // `Interval.of(0.0F, 1.0F)` (`SimpleDensityFunction`).
        Node::BlendAlpha => (0.0, 1.0),
        // `Interval.INFINITE` (`SimpleDensityFunction`).
        Node::BlendOffset => (-inf, inf),
        // `Beardifier.RANGE` (`SimpleDensityFunction`).
        Node::Beardifier => (-inf, inf),
        // The blender can move the value arbitrarily (alpha/offset are external), so the
        // input interval is not a sound bound here.
        Node::BlendDensity(_) => (-inf, inf),
        Node::RangeChoice {
            when_in_range,
            when_out_of_range,
            ..
        } => (
            min_v[*when_in_range as usize].min(min_v[*when_out_of_range as usize]),
            max_v[*when_in_range as usize].max(max_v[*when_out_of_range as usize]),
        ),
        Node::IntervalSelect { functions, .. } => (
            functions.iter().map(|f| min_v[*f as usize]).fold(inf, f32::min),
            functions
                .iter()
                .map(|f| max_v[*f as usize])
                .fold(f32::NEG_INFINITY, f32::max),
        ),
        Node::Spline(s) => spline_bounds(s, min_v, max_v),
        Node::Cache(input) => (min_v[*input as usize], max_v[*input as usize]),
        Node::Interpolated { input, .. } => {
            // Trilinear interpolation of corners in the input interval, but the f32
            // `lerp3` differences can overflow at extreme magnitudes.
            let (lo, hi) = (min_v[*input as usize], max_v[*input as usize]);
            let mag = lo.abs().max(hi.abs()) as f64;
            if !mag.is_finite() || mag > f32::MAX as f64 * 0.25 {
                (-inf, inf)
            } else {
                let extra = mag * 2f64.powi(-18);
                ((lo as f64 - extra) as f32, (hi as f64 + extra) as f32)
            }
        }
        Node::FindTopSurface { lower_bound, .. } => (*lower_bound as f32, inf),
        Node::OldBlendedNoise(i) => {
            let m = blended[*i as usize].0.range_max();
            (-m, m)
        }
        // `Interval.of(-0.84375F, 0.5625F)` (`EndIslandFunction`).
        Node::EndIsland(_) => (-0.84375, 0.5625),
        // `Interval.of(0.0F, 1.0F / 0.0F)`
        // (`DistanceToPointFunction`).
        Node::DistanceToPoint { .. } => (0.0, inf),
    }
}

fn unary_bounds(kind: UnaryKind, lo: f32, hi: f32) -> (f32, f32) {
    let inf = f32::INFINITY;
    match kind {
        UnaryKind::Abs => {
            let a = lo.abs();
            let b = hi.abs();
            if lo <= 0.0 && hi >= 0.0 {
                (0.0, a.max(b))
            } else {
                (a.min(b), a.max(b))
            }
        }
        UnaryKind::Square => {
            let a = lo * lo;
            let b = hi * hi;
            if lo <= 0.0 && hi >= 0.0 {
                (0.0, a.max(b))
            } else {
                (a.min(b), a.max(b))
            }
        }
        UnaryKind::Cube => (lo * lo * lo, hi * hi * hi),
        UnaryKind::Sqrt => {
            let a = lo.max(0.0).sqrt();
            let b = hi.max(0.0).sqrt();
            (a.min(b), a.max(b))
        }
        UnaryKind::HalfNegative => (lo.min(lo * 0.5), hi.max(hi * 0.5)),
        UnaryKind::QuarterNegative => (lo.min(lo * 0.25), hi.max(hi * 0.25)),
        UnaryKind::Reciprocal => (-inf, inf),
        UnaryKind::Negate => (-hi, -lo),
        UnaryKind::Squeeze => {
            let a = UnaryKind::Squeeze.apply(lo);
            let b = UnaryKind::Squeeze.apply(hi);
            (a.min(b), a.max(b))
        }
        UnaryKind::Log => (UnaryKind::Log.apply(lo), UnaryKind::Log.apply(hi)),
        UnaryKind::Sign => (-1.0, 1.0),
    }
}

fn binary_bounds(kind: BinaryKind, min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    match kind {
        BinaryKind::Add => (min1 + min2, max1 + max2),
        BinaryKind::Sub => (min1 - max2, max1 - min2),
        BinaryKind::Mul => mul_bounds(min1, max1, min2, max2),
        BinaryKind::Div => {
            if min2 > 0.0 || max2 < 0.0 {
                mul_bounds(min1, max1, 1.0 / max2, 1.0 / min2)
            } else {
                (f32::NEG_INFINITY, f32::INFINITY)
            }
        }
        BinaryKind::Min => (min1.min(min2), max1.min(max2)),
        BinaryKind::Max => (min1.max(min2), max1.max(max2)),
    }
}

fn mul_bounds(min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    // `Interval.mul`. A `0 * ±inf` corner produces NaN, and the `f32::min`/`max`
    // fold would silently swallow it, leaving finite-looking endpoints that
    // pruning would trust — so check every corner product first: any NaN
    // widens to the full range.
    let ps = [min1 * min2, min1 * max2, max1 * min2, max1 * max2];
    if ps.iter().any(|p| p.is_nan()) {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }
    (
        ps.iter().copied().fold(f32::INFINITY, f32::min),
        ps.iter().copied().fold(f32::NEG_INFINITY, f32::max),
    )
}

/// The blender's per-block samples that a density tree reads at its blend nodes
/// (`Blender.OutputBuffer.getAlpha`/`getOffset`, `Blender.blendDensity`). Implemented by the chunk's blender.
/// A corner grid of one interpolated layer's input (see `DensityFunction::corner_grid`).
struct CornerGrid {
    grid: Vec<f32>,
    count_x: i32,
    count_y: i32,
    count_z: i32,
    min_cell: (i32, i32, i32),
    cell: (i32, i32),
}

pub trait BlendSamples {
    /// The alpha of the quart column at block `(x, z)` (`BlendAlpha`).
    fn alpha(&self, x: i32, z: i32) -> f32;
    /// The height offset of the quart column at block `(x, z)` (`BlendOffset`).
    fn offset(&self, x: i32, z: i32) -> f32;
    /// The blended density of block `(x, y, z)` from the tree's value there (`BlendDensity`).
    fn density(&self, x: i32, y: i32, z: i32, input: f32) -> f32;
}

/// Density types `compile_typed` compiles (bare names; the `minecraft:` prefix is optional).
const DENSITY_TYPES: &[&str] = &[
    "constant", "abs", "square", "cube", "sqrt", "half_negative", "quarter_negative", "reciprocal",
    "negate", "squeeze", "log", "sign", "add", "sub", "mul", "div", "min", "max", "clamp", "floor",
    "round", "ceil", "truncate", "pow", "lerp", "gradient", "slice", "interpolated", "upscale", "cache",
    "blend_alpha", "blend_offset", "blend_density", "beardifier", "noise", "shift", "shift_a",
    "shift_b", "interval_select", "range_choice", "spline", "old_blended_noise", "end_outer_islands",
    "find_top_surface", "distance_to_point",
];

/// One field a density node's codec reads, mirroring the `unwrap()`s in
/// `Compiler::compile_typed`.
#[derive(Clone, Copy)]
enum NodeField {
    /// A `Codec.FLOAT`/`Codec.DOUBLE` scalar.
    Number(&'static str),
    /// A `Codec.INT` scalar.
    Integer(&'static str),
    /// A nested `DensityFunction` document (the walker recurses into it).
    Child(&'static str),
    /// `Direction.Axis` (`"x"`, `"y"`, `"z"`).
    Axis(&'static str),
    /// `DistanceMetric` (`euclidean`, `euclidean_squared`, `manhattan`, `chebyshev`).
    Metric(&'static str),
    /// `Vec3i.CODEC`: exactly three integers.
    Vec3(&'static str),
    /// `Codec.FLOAT.listOf()`.
    Numbers(&'static str),
    /// `DensityFunction.CODEC.listOf()`.
    Children(&'static str),
    /// `CubicSpline.CODEC` (`coordinate` + `points`).
    Spline(&'static str),
}

/// The fields each density-function node reads, mirroring
/// `Compiler::compile_typed`. A pack document that omits or mistypes one of
/// them would panic a chunkgen worker (`xz_scale`, `point[0]`, …), so it is a
/// load error naming the field instead (`RegistryDataLoader`).
fn node_fields(bare: &str) -> &'static [NodeField] {
    const UNARY: &[NodeField] = &[NodeField::Child("input")];
    const BINARY: &[NodeField] = &[NodeField::Child("left"), NodeField::Child("right")];
    const ROUND: &[NodeField] = &[NodeField::Child("input"), NodeField::Child("multiple")];
    match bare {
        "constant" => &[NodeField::Number("value")],
        "abs" | "square" | "cube" | "sqrt" | "half_negative" | "quarter_negative" | "reciprocal"
        | "negate" | "squeeze" | "log" | "sign" | "cache" | "blend_density" => UNARY,
        "add" | "sub" | "mul" | "div" | "min" | "max" => BINARY,
        "clamp" => &[
            NodeField::Child("input"),
            NodeField::Number("min"),
            NodeField::Number("max"),
        ],
        "floor" | "round" | "ceil" | "truncate" => ROUND,
        "pow" => &[NodeField::Child("base"), NodeField::Child("exponent")],
        "lerp" => &[
            NodeField::Child("alpha"),
            NodeField::Child("first"),
            NodeField::Child("second"),
        ],
        "gradient" => &[
            NodeField::Axis("axis"),
            NodeField::Integer("from_coordinate"),
            NodeField::Integer("to_coordinate"),
            NodeField::Number("from_value"),
            NodeField::Number("to_value"),
        ],
        "slice" => &[
            NodeField::Child("input"),
            NodeField::Axis("axis"),
            NodeField::Integer("coordinate"),
        ],
        "interpolated" => &[
            NodeField::Child("input"),
            NodeField::Integer("cell_size_xz"),
            NodeField::Integer("cell_size_y"),
        ],
        "upscale" => &[NodeField::Child("input")],
        "noise" => &[NodeField::Number("xz_scale"), NodeField::Number("y_scale")],
        // `noise` is checked by the registry walk (`noise_known`).
        "shift" | "shift_a" | "shift_b" | "blend_alpha" | "blend_offset" | "beardifier"
        | "old_blended_noise" | "end_outer_islands" => &[],
        "interval_select" => &[
            NodeField::Child("input"),
            NodeField::Numbers("thresholds"),
            NodeField::Children("functions"),
        ],
        "range_choice" => &[
            NodeField::Child("input"),
            NodeField::Number("min_inclusive"),
            NodeField::Number("max_exclusive"),
            NodeField::Child("when_in_range"),
            NodeField::Child("when_out_of_range"),
        ],
        "spline" => &[NodeField::Spline("spline")],
        "find_top_surface" => &[
            NodeField::Child("density"),
            NodeField::Child("upper_bound"),
            NodeField::Integer("lower_bound"),
            NodeField::Integer("cell_height"),
        ],
        "distance_to_point" => &[NodeField::Vec3("point"), NodeField::Metric("metric")],
        _ => &[],
    }
}

fn density_field(path: &str, key: &str) -> String {
    if path.is_empty() {
        format!("/{key}")
    } else {
        format!("{path}.{key}")
    }
}

/// One node's own fields, as `Compiler::compile_typed` reads them.
fn validate_node_fields(v: &Value, bare: &str, path: &str) -> Result<(), String> {
    for need in node_fields(bare) {
        let (at, ok) = match need {
            NodeField::Number(key) => (density_field(path, key), v.get(*key).and_then(Value::as_f64).is_some()),
            NodeField::Integer(key) => (density_field(path, key), v.get(*key).and_then(Value::as_i64).is_some()),
            NodeField::Child(key) => (density_field(path, key), v.get(*key).is_some_and(|c| !c.is_null())),
            NodeField::Axis(key) => (
                density_field(path, key),
                matches!(v.get(*key).and_then(Value::as_str), Some("x" | "y" | "z")),
            ),
            NodeField::Metric(key) => (
                density_field(path, key),
                matches!(
                    v.get(*key).and_then(Value::as_str),
                    Some("euclidean" | "euclidean_squared" | "manhattan" | "chebyshev")
                ),
            ),
            NodeField::Vec3(key) => {
                let point = &v[*key];
                let ints = point.as_array().is_some_and(|a| {
                    a.len() == 3 && a.iter().all(|n| n.as_i64().is_some())
                });
                (density_field(path, key), ints)
            }
            NodeField::Numbers(key) => {
                let list = &v[*key];
                let nums = list
                    .as_array()
                    .is_some_and(|a| a.iter().all(|n| n.as_f64().is_some()));
                (density_field(path, key), nums)
            }
            NodeField::Children(key) => {
                let list = &v[*key];
                let docs = list
                    .as_array()
                    .is_some_and(|a| a.iter().all(|n| n.is_object()));
                (density_field(path, key), docs)
            }
            NodeField::Spline(key) => {
                validate_spline_node(&v[*key], &density_field(path, key))?;
                continue;
            }
        };
        if !ok {
            return Err(format!("density type {bare}: `{at}` is missing or has the wrong type"));
        }
    }
    Ok(())
}

/// `CubicSpline.CODEC` (`CubicSpline`): `coordinate` (a
/// `DensityFunction`) plus `points`, each `{location, derivative, value}` with
/// `value` either a number or a nested spline.
fn validate_spline_node(v: &Value, path: &str) -> Result<(), String> {
    let points = v
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{path}: a spline needs a `points` list"))?;
    for (i, point) in points.iter().enumerate() {
        let here = format!("{path}.points[{i}]");
        if point.get("location").and_then(Value::as_f64).is_none() {
            return Err(format!("{here}: `location` must be a number"));
        }
        if point.get("derivative").and_then(Value::as_f64).is_none() {
            return Err(format!("{here}: `derivative` must be a number"));
        }
        let value = &point["value"];
        if value.get("coordinate").is_some() {
            validate_spline_node(value, &format!("{here}.value"))?;
        } else if value.as_f64().is_none() {
            return Err(format!("{here}: `value` must be a number or a spline"));
        }
    }
    Ok(())
}

/// Checks a density document from pack input before it reaches the compiler: every `old_blended_noise` node
/// must carry the scales `BlendedNoise::try_from_json` reads, every density type must be one the compiler
/// knows, and every field the compiler `unwrap()`s must be present with its codec's type.
/// Returns the reason for the first bad node.
pub fn validate_density_document(v: &Value) -> Result<(), String> {
    validate_density_document_with(v, &|_| true)
}

/// [`validate_density_document`] plus the registry check the compiler would otherwise panic on: a noise node's
/// `noise` must name a `worldgen/noise` entry, for which `noise_known` answers true. Inline noise parameters are
/// refused: vanilla resolves a noise holder by its registry key and throws without one
/// (`RandomState`, `parameters.unwrapKey().orElseThrow()`), so a pack cannot use them either.
pub fn validate_density_document_with(v: &Value, noise_known: &dyn Fn(&str) -> bool) -> Result<(), String> {
    validate_density_at(v, noise_known, "")
}

fn validate_density_at(
    v: &Value,
    noise_known: &dyn Fn(&str) -> bool,
    path: &str,
) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if let Some(ty) = map.get("type").and_then(Value::as_str) {
                let bare = ty.strip_prefix("minecraft:").unwrap_or(ty);
                if !DENSITY_TYPES.contains(&bare) {
                    return Err(format!("unknown density type {ty}"));
                }
                if matches!(bare, "noise" | "shift" | "shift_a" | "shift_b") {
                    match map.get("noise") {
                        Some(Value::String(id)) if noise_known(&canon(id)) => {}
                        Some(Value::String(id)) => return Err(format!("unknown noise {id}")),
                        Some(_) => {
                            return Err(format!(
                                "density type {ty}: inline noise parameters are not supported, reference a noise by id"
                            ))
                        }
                        None => return Err(format!("density type {ty} has no noise")),
                    }
                }
                if bare == "old_blended_noise" {
                    crate::synth263::BlendedNoise::try_from_json(v)?;
                }
                validate_node_fields(v, bare, path)?;
            }
            for (key, child) in map {
                validate_density_at(child, noise_known, &density_field(path, key))?;
            }
            Ok(())
        }
        Value::Array(items) => items.iter().enumerate().try_for_each(|(i, child)| {
            validate_density_at(child, noise_known, &format!("{path}[{i}]"))
        }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use crate::random_state::RandomState;

    #[test]
    fn volume_column_memo_matches_single_point_bits() {
        for seed in [332303982i64, 0] {
            let rs = RandomState::create("minecraft:overworld", seed);
            for field in ["continents", "final_density"] {
                let df = rs.router_field(field).clone();
                let root = df.root();
                // Atypical Y sequences: unaligned, duplicated and negative
                // coordinates in non-sorted order — memo reuse must be
                // transparent whatever the evaluation order is.
                let ys = [-64, -63, -1, 0, 7, 8, 63, 320, 319, -64, 100, 7];
                for (x, z) in [(0, 0), (3, -7), (-129, 65), (1024, -2048)] {
                    let mut got = [0.0f32; 12];
                    df.fill_eval_volume_column(root, x, z, None, |i| ys[i], &mut got);
                    for (i, y) in ys.iter().enumerate() {
                        assert_eq!(
                            got[i].to_bits(),
                            df.eval_volume_with(root, x, *y, z, None).to_bits(),
                            "{field} seed={seed} ({x},{y},{z})"
                        );
                    }
                }
                // The exact-column entry point rides the same column memo.
                let exact = df.sample_column_exact(&ys, 3, -7);
                for (i, y) in ys.iter().enumerate() {
                    assert_eq!(
                        exact[i].to_bits(),
                        df.eval_volume_with(root, 3, *y, -7, None).to_bits(),
                        "exact {field} seed={seed} y={y}"
                    );
                }
            }
        }
    }

    /// Release A/B: column-memoized `final_density` volume evaluations (the
    /// corner-grid workload) vs the same points evaluated one by one.
    #[test]
    #[ignore = "release bench: cargo test -p mc-worldgen --release wave_bench_noise_column -- --ignored --nocapture"]
    fn wave_bench_noise_column() {
        use std::time::{Duration, Instant};
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let df = rs.router_field("final_density").clone();
        let root = df.root();
        let ys: Vec<i32> = (-64..320).step_by(8).collect();
        let cols = [(0, 0), (37, -91), (-128, 64), (1024, 2048), (-4096, 777)];
        let mut cand = vec![0.0f32; ys.len()];
        // Parity on every column before timing either side.
        for &(x, z) in &cols {
            df.fill_eval_volume_column(root, x, z, None, |i| ys[i], &mut cand);
            for (i, y) in ys.iter().enumerate() {
                assert_eq!(
                    cand[i].to_bits(),
                    df.eval_volume_with(root, x, *y, z, None).to_bits(),
                    "({x},{y},{z})"
                );
            }
        }
        let target = Duration::from_millis(150);
        let (mut cand_total, mut ref_total) = (Duration::ZERO, Duration::ZERO);
        let mut sink = 0u32;
        let mut round = 0u32;
        while cand_total < target || ref_total < target {
            round += 1;
            let run_cand = |cand_total: &mut Duration, sink: &mut u32, cand: &mut [f32]| {
                let start = Instant::now();
                for &(x, z) in &cols {
                    df.fill_eval_volume_column(root, x, z, None, |i| ys[i], cand);
                    for v in cand.iter() {
                        *sink ^= v.to_bits();
                    }
                }
                *cand_total += start.elapsed();
            };
            let run_ref = |ref_total: &mut Duration, sink: &mut u32, reference: &mut [f32]| {
                let start = Instant::now();
                for &(x, z) in &cols {
                    for (i, y) in ys.iter().enumerate() {
                        reference[i] = df.eval_volume_with(root, x, *y, z, None);
                    }
                    for v in reference.iter() {
                        *sink ^= v.to_bits();
                    }
                }
                *ref_total += start.elapsed();
            };
            let mut reference = vec![0.0f32; ys.len()];
            if round % 2 == 0 {
                run_cand(&mut cand_total, &mut sink, &mut cand);
                run_ref(&mut ref_total, &mut sink, &mut reference);
            } else {
                run_ref(&mut ref_total, &mut sink, &mut reference);
                run_cand(&mut cand_total, &mut sink, &mut cand);
            }
        }
        println!(
            "wave_bench_noise_column final_density volume column ({} cols x {} ys): candidate {:?}, single_point {:?}, speedup {:.2}x",
            cols.len(),
            ys.len(),
            cand_total,
            ref_total,
            ref_total.as_secs_f64() / cand_total.as_secs_f64()
        );
        std::hint::black_box(sink);
    }

    use serde_json::json;

    use super::*;

    fn compile(v: &Value) -> DensityFunction {
        compile_with(&FxHashMap::default(), v)
    }

    /// `compile` plus a `worldgen/noise` registry carrying one minimal
    /// `minecraft:offset` entry for tests that instantiate noise.
    fn compile_with_noise(v: &Value) -> DensityFunction {
        let mut noise_params = FxHashMap::default();
        noise_params.insert(
            "minecraft:offset".to_string(),
            NoiseParameters::try_from_json(&json!({
                "base_amplitude": 1.0,
                "base_octave": 0,
                "octave_count": 1,
            }))
            .unwrap(),
        );
        compile_with(&noise_params, v)
    }

    fn compile_with(
        noise_params: &FxHashMap<String, NoiseParameters>,
        v: &Value,
    ) -> DensityFunction {
        let density_json = FxHashMap::default();
        let mut c = Compiler::new(
            &density_json,
            noise_params,
            42,
            false,
            mc_random::PositionalRandomFactory::legacy(42),
        );
        let root = c.compile_value(v);
        c.finish(root)
    }

    fn eval(df: &DensityFunction, x: i32, y: i32, z: i32) -> f32 {
        df.compute(FunctionContext::new(x, y, z))
    }

    /// `gradient` on `axis`, coordinate `0..=10`, values `from_value..=to_value`
    /// (clamped tiling), so the value at coordinate `k` is linear and controllable.
    fn gradient(axis: &str, from_value: f32, to_value: f32) -> Value {
        json!({
            "type": "gradient",
            "axis": axis,
            "from_coordinate": 0,
            "to_coordinate": 10,
            "from_value": from_value,
            "to_value": to_value,
        })
    }

    fn range_choice(input: Value, min: f32, max: f32, in_v: f32, out_v: f32) -> Value {
        json!({
            "type": "range_choice",
            "input": input,
            "min_inclusive": min,
            "max_exclusive": max,
            "when_in_range": in_v,
            "when_out_of_range": out_v,
        })
    }

    #[test]
    fn range_choice_always_out_pruned_including_nan_input() {
        // sqrt(gradient) is NaN for x < 5, in [0, 2] otherwise; the range [10, 20) is
        // unreachable for finite values and NaN also selects the out branch, so the
        // choice folds to the out constant with identical observable results.
        let doc = range_choice(
            json!({"type": "sqrt", "input": gradient("x", -4.0, 4.0)}),
            10.0,
            20.0,
            111.0,
            222.0,
        );
        let df = compile(&doc);
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.range_choice_to_out_of_range, 1);
        assert_eq!(stats.range_choice_to_in_range, 0);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if v.to_bits() == 222.0f32.to_bits()));
        for x in [0, 5, 10] {
            assert_eq!(eval(&df, x, 0, 0).to_bits(), 222.0f32.to_bits(), "x={x}");
        }
    }

    #[test]
    fn range_choice_always_in_blocked_by_may_nan() {
        // Same sqrt input, range [0, 10): finite values are always in range, but the
        // input can be NaN (negative gradient), so pruning to the in branch would be
        // wrong — the node must survive and evaluate NaN to the out branch.
        let doc = range_choice(
            json!({"type": "sqrt", "input": gradient("x", -4.0, 4.0)}),
            0.0,
            10.0,
            111.0,
            222.0,
        );
        let df = compile(&doc);
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.range_choice_to_in_range, 0);
        assert_eq!(stats.range_choice_to_out_of_range, 0);
        assert!(matches!(df.node(df.root()), Node::RangeChoice { .. }));
        assert_eq!(eval(&df, 0, 0, 0), 222.0);
        assert_eq!(eval(&df, 10, 0, 0), 111.0);
        assert_eq!(eval(&df, 5, 0, 0), 111.0);
    }

    #[test]
    fn range_choice_always_in_pruned() {
        let doc = range_choice(
            json!({"type": "clamp", "input": gradient("y", -2.0, 2.0), "min": -5.0, "max": 5.0}),
            -10.0,
            10.0,
            7.0,
            9.0,
        );
        let df = compile(&doc);
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.range_choice_to_in_range, 1);
        assert_eq!(stats.clamp_identity, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if *v == 7.0));
        for y in [0, 5, 10] {
            assert_eq!(eval(&df, 0, y, 0), 7.0, "y={y}");
        }
        // The pruned-away input depended on Y; the surviving constant must not.
        assert!(!df.depends_on_axis(df.root(), Axis::Y));
    }

    #[test]
    fn clamp_prune_decision_edges() {
        // Identity holds even for may-NaN inputs: clamp passes NaN through untouched.
        assert_eq!(clamp_prune(-1.0, 1.0, true, -2.0, 2.0), Some(ClampPrune::Identity));
        assert_eq!(clamp_prune(-5.0, -1.0, false, 0.0, 10.0), Some(ClampPrune::ToMin(0.0)));
        assert_eq!(clamp_prune(5.0, 9.0, false, 0.0, 3.0), Some(ClampPrune::ToMax(3.0)));
        // Signed-zero ambiguity: input interval contains ±0 and the bound is ±0, so
        // clamp can return the input's zero sign instead of the bound's — no fold.
        assert_eq!(clamp_prune(-1.0, 0.0, false, 0.0, 10.0), None);
        assert_eq!(clamp_prune(0.0, 1.0, false, -10.0, 0.0), None);
        // may-NaN blocks constant folds (a NaN input passes through clamp unchanged).
        assert_eq!(clamp_prune(-5.0, -1.0, true, 0.0, 10.0), None);
        // min > max: clamp returns one of the bounds, never the input. Strict
        // separation still folds (every input takes the same branch); straddling the
        // min does not.
        assert_eq!(clamp_prune(0.0, 10.0, true, 5.0, 3.0), None);
        assert_eq!(clamp_prune(4.0, 6.0, false, 5.0, 3.0), None);
        assert_eq!(clamp_prune(0.0, 4.0, false, 5.0, 3.0), Some(ClampPrune::ToMin(5.0)));
        assert_eq!(clamp_prune(6.0, 9.0, false, 5.0, 3.0), Some(ClampPrune::ToMax(3.0)));
        // hi == min exactly with a non-zero bound: v == min returns v, whose bits equal
        // the (non-zero) bound's bits, so folding is exact.
        assert_eq!(clamp_prune(-2.0, 3.0, false, 3.0, 9.0), Some(ClampPrune::ToMin(3.0)));
    }

    #[test]
    fn clamp_integration_bit_exact() {
        // Identity: gradient in [0, 1] clamped to [-5, 5] compiles away the clamp.
        let df = compile(&json!({
            "type": "clamp", "input": gradient("x", 0.0, 1.0), "min": -5.0, "max": 5.0
        }));
        assert_eq!(df.graph_reduction_stats().clamp_identity, 1);
        assert_eq!(eval(&df, 0, 0, 0).to_bits(), 0.0f32.to_bits());
        assert_eq!(eval(&df, 10, 0, 0), 1.0);

        // Constant fold to min: gradient always <= -1 < min 0.
        let df = compile(&json!({
            "type": "clamp", "input": gradient("x", -3.0, -1.0), "min": 0.0, "max": 10.0
        }));
        assert_eq!(df.graph_reduction_stats().clamp_to_min, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if v.to_bits() == 0));
        assert_eq!(eval(&df, 0, 0, 0).to_bits(), 0);

        // Signed zero must survive: negate(+0) = -0, clamp(-0, +0, 5) returns -0.
        // The widened bounds correctly block the (bit-changing) fold to +0.
        let df = compile(&json!({
            "type": "clamp",
            "input": {"type": "negate", "input": gradient("x", 0.0, 1.0)},
            "min": 0.0, "max": 5.0
        }));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.clamp_to_min, 0);
        assert_eq!(stats.clamp_identity, 0);
        assert!(matches!(df.node(df.root()), Node::Clamp { .. }));
        assert_eq!(eval(&df, 0, 0, 0).to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn min_max_prune_decisions_and_integration() {
        // Strict separation prunes; a may-NaN winner or a touching (non-strict)
        // separation does not (signed-zero/equality hazards live at the touch point).
        assert_eq!(
            minmax_winner(BinaryKind::Min, (0.0, 1.0, false), (2.0, 3.0, true)),
            Some(MinMaxWinner::Left)
        );
        assert_eq!(minmax_winner(BinaryKind::Min, (0.0, 1.0, true), (2.0, 3.0, false)), None);
        assert_eq!(minmax_winner(BinaryKind::Min, (0.0, 1.0, false), (1.0, 2.0, false)), None);
        assert_eq!(
            minmax_winner(BinaryKind::Max, (5.0, 6.0, false), (0.0, 1.0, false)),
            Some(MinMaxWinner::Left)
        );
        assert_eq!(
            minmax_winner(BinaryKind::Max, (0.0, 1.0, false), (5.0, 6.0, false)),
            Some(MinMaxWinner::Right)
        );

        // min(gx in [0,1], gz in [5,6]) is provably gx.
        let df = compile(&json!({
            "type": "min", "left": gradient("x", 0.0, 1.0), "right": gradient("z", 5.0, 6.0)
        }));
        assert_eq!(df.graph_reduction_stats().min_max_pruned, 1);
        assert!(matches!(df.node(df.root()), Node::Gradient { axis: Axis::X, .. }));
        assert_eq!(eval(&df, 10, 0, 0), 1.0);
        assert_eq!(eval(&df, 0, 0, 0), 0.0);

        // Overlapping bounds: no prune, plain evaluation.
        let df = compile(&json!({
            "type": "min", "left": gradient("x", -4.0, 4.0), "right": gradient("z", -4.0, 4.0)
        }));
        assert_eq!(df.graph_reduction_stats().min_max_pruned, 0);
        assert_eq!(eval(&df, 10, 0, 0), -4.0);
        assert_eq!(eval(&df, 0, 0, 10), -4.0);
    }

    #[test]
    fn interval_select_pruning() {
        // Pure kept-range decisions, including the NaN tail rule.
        let t = [0.0f32, 10.0, 20.0];
        assert_eq!(interval_select_kept_range(-5.0, -1.0, false, &t), (0, 0));
        assert_eq!(interval_select_kept_range(25.0, 30.0, false, &t), (3, 3));
        assert_eq!(interval_select_kept_range(5.0, 15.0, false, &t), (1, 2));
        assert_eq!(interval_select_kept_range(-5.0, 5.0, true, &t), (0, 3));

        // Input in [-4, 4] with thresholds [10, 20] always selects function 0.
        let df = compile(&json!({
            "type": "interval_select",
            "input": gradient("x", -4.0, 4.0),
            "thresholds": [10.0, 20.0],
            "functions": [111.0, 222.0, 333.0],
        }));
        assert_eq!(df.graph_reduction_stats().interval_select_to_function, 1);
        assert_eq!(eval(&df, 0, 0, 0), 111.0);
        assert_eq!(eval(&df, 10, 0, 0), 111.0);

        // Input in [-1, 1] with thresholds [-2, 0, 2]: only functions 1 and 2 survive;
        // the trimmed select must agree with the original selection at the edges.
        let df = compile(&json!({
            "type": "interval_select",
            "input": gradient("x", -1.0, 1.0),
            "thresholds": [-2.0, 0.0, 2.0],
            "functions": [10.0, 20.0, 30.0, 40.0],
        }));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.interval_select_thresholds_dropped, 2);
        assert!(matches!(
            df.node(df.root()),
            Node::IntervalSelect { thresholds, functions, .. }
                if thresholds.len() == 1 && functions.len() == 2
        ));
        assert_eq!(eval(&df, 0, 0, 0), 20.0);
        assert_eq!(eval(&df, 10, 0, 0), 30.0);
    }

    #[test]
    fn spline_constant_fold_and_trim() {
        // All values equal (finite, non-zero), all derivatives zero: folds to a constant.
        let df = compile(&json!({
            "type": "spline",
            "spline": {
                "coordinate": gradient("x", 0.0, 1.0),
                "points": [
                    {"location": -1.0, "derivative": 0.0, "value": 2.5},
                    {"location": 0.0, "derivative": 0.0, "value": 2.5},
                    {"location": 1.0, "derivative": 0.0, "value": 2.5},
                ],
            }
        }));
        assert_eq!(df.graph_reduction_stats().spline_constant_folded, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if v.to_bits() == 2.5f32.to_bits()));
        assert_eq!(eval(&df, 0, 0, 0), 2.5);
        assert_eq!(eval(&df, 10, 0, 0), 2.5);

        // Coordinate in [0, 1]: the segments below location 0 and above location 2 are
        // unreachable, so points 0 (loc -2) and 6 (loc 3) drop; evaluation at the kept
        // locations is unchanged.
        let df = compile(&json!({
            "type": "spline",
            "spline": {
                "coordinate": gradient("x", 0.0, 1.0),
                "points": [
                    {"location": -2.0, "derivative": 0.0, "value": 10.0},
                    {"location": -1.0, "derivative": 0.0, "value": 20.0},
                    {"location": 0.0, "derivative": 0.0, "value": 30.0},
                    {"location": 0.5, "derivative": 0.0, "value": 40.0},
                    {"location": 1.0, "derivative": 0.0, "value": 50.0},
                    {"location": 2.0, "derivative": 0.0, "value": 60.0},
                    {"location": 3.0, "derivative": 0.0, "value": 70.0},
                ],
            }
        }));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.spline_points_dropped, 2, "{stats:?}");
        assert!(matches!(
            df.node(df.root()),
            Node::Spline(s) if s.headers.iter().map(|h| h.len).sum::<u16>() == 5
        ));
        assert_eq!(eval(&df, 0, 0, 0), 30.0);
        assert_eq!(eval(&df, 5, 0, 0), 40.0);
        assert_eq!(eval(&df, 10, 0, 0), 50.0);
    }

    #[test]
    fn spline_bounds_cover_hermite_overshoot() {
        // Values are all zero but derivative 100 at location 0 overshoots to 12.5 at
        // t=0.5; the old constants-only hull [0, 0] would miss it.
        let df = compile(&json!({
            "type": "spline",
            "spline": {
                "coordinate": gradient("x", 0.0, 1.0),
                "points": [
                    {"location": 0.0, "derivative": 100.0, "value": 0.0},
                    {"location": 1.0, "derivative": 0.0, "value": 0.0},
                ],
            }
        }));
        let root = df.root();
        assert!(df.max_value(root) > 12.0, "hi={}", df.max_value(root));
        assert_eq!(eval(&df, 5, 0, 0).to_bits(), 12.5f32.to_bits());
    }

    #[test]
    fn depends_on_axis_and_y_invariant_api() {
        // Gradient X: depends on X only.
        let df = compile(&gradient("x", 0.0, 1.0));
        let root = df.root();
        assert!(df.depends_on_axis(root, Axis::X));
        assert!(!df.depends_on_axis(root, Axis::Y));
        assert!(!df.depends_on_axis(root, Axis::Z));
        assert!(df.is_y_invariant_node(root));
        assert!(df.is_y_independent());

        // Gradient Y: depends on Y.
        let df = compile(&gradient("y", 0.0, 1.0));
        assert!(df.depends_on_axis(df.root(), Axis::Y));
        assert!(!df.is_y_independent());

        // Slice on Y fixes y: the Y-gradient underneath becomes constant.
        let df = compile(&json!({
            "type": "slice", "axis": "y", "coordinate": 3,
            "input": gradient("y", 0.0, 10.0),
        }));
        let root = df.root();
        assert!(!df.depends_on_axis(root, Axis::X));
        assert!(!df.depends_on_axis(root, Axis::Y));
        assert!(!df.depends_on_axis(root, Axis::Z));
        assert_eq!(eval(&df, 0, 99, 0), 3.0);
        assert_eq!(eval(&df, 7, -50, 2), 3.0);

        // Add(Gradient(X), Slice(Y, Gradient(Y))) depends on X only.
        let df = compile(&json!({
            "type": "add",
            "left": gradient("x", 0.0, 10.0),
            "right": {"type": "slice", "axis": "y", "coordinate": 3, "input": gradient("y", 0.0, 10.0)},
        }));
        let root = df.root();
        assert!(df.depends_on_axis(root, Axis::X));
        assert!(!df.depends_on_axis(root, Axis::Y));
        assert!(df.is_y_independent());
        assert_eq!(eval(&df, 10, 0, 0), 13.0);

        // Spline over a Z gradient depends on Z only.
        let df = compile(&json!({
            "type": "spline",
            "spline": {
                "coordinate": gradient("z", 0.0, 1.0),
                "points": [
                    {"location": 0.0, "derivative": 1.0, "value": 0.0},
                    {"location": 1.0, "derivative": 1.0, "value": 1.0},
                ],
            }
        }));
        let root = df.root();
        assert!(matches!(df.node(root), Node::Spline(_)));
        assert!(df.depends_on_axis(root, Axis::Z));
        assert!(!df.depends_on_axis(root, Axis::X));
        assert!(!df.depends_on_axis(root, Axis::Y));
    }

    #[test]
    fn binary_may_nan_div_and_inf_cases() {
        // The evaluator short-circuits `left == 0` to +0 before dividing.
        // Division by zero is therefore ±inf (or the short-circuited +0).
        // `x / 0` is ±inf (not NaN) and `0 / 0` is short-circuited to +0 by the
        // evaluator, so a zero-crossing divisor does NOT flag may-NaN.
        assert!(!binary_may_nan(BinaryKind::Div, (1.0, 1.0, false), (-1.0, 1.0, false)));
        assert!(!binary_may_nan(BinaryKind::Div, (1.0, 2.0, false), (0.0, 0.0, false)));
        assert!(!binary_may_nan(BinaryKind::Div, (0.0, 0.0, false), (0.0, 0.0, false)));
        assert!(!binary_may_nan(BinaryKind::Div, (1.0, 2.0, false), (1.0, 4.0, false)));
        // inf/inf is the only real NaN source besides flagged operands.
        assert!(binary_may_nan(
            BinaryKind::Div,
            (f32::NEG_INFINITY, f32::INFINITY, false),
            (0.0, f32::INFINITY, false)
        ));
        // mul keeps its 0*inf case.
        assert!(binary_may_nan(
            BinaryKind::Mul,
            (0.0, f32::INFINITY, false),
            (-1.0, 1.0, false)
        ));
        // mul/div constants fold through the same table: l==0 always +0.
        assert!(!binary_may_nan(
            BinaryKind::Mul,
            (0.0, 0.0, false),
            (f32::NEG_INFINITY, f32::INFINITY, false)
        ));
        assert!(!binary_may_nan(
            BinaryKind::Div,
            (0.0, 0.0, false),
            (f32::NEG_INFINITY, f32::INFINITY, false)
        ));
    }

    #[test]
    fn mul_bounds_nan_corner_widens() {
        // A `0 * inf` corner must widen to the full range — the min/max fold
        // swallows NaN, which previously produced a finite-looking (unsound)
        // interval such as [inf, inf] for `[0, 1] * [inf, inf]`.
        assert_eq!(
            mul_bounds(0.0, 1.0, f32::INFINITY, f32::INFINITY),
            (f32::NEG_INFINITY, f32::INFINITY)
        );
        assert_eq!(
            mul_bounds(-1.0, 2.0, 0.0, f32::INFINITY),
            (f32::NEG_INFINITY, f32::INFINITY)
        );
        assert_eq!(mul_bounds(-1.0, 2.0, 3.0, 4.0), (-4.0, 8.0));
        assert_eq!(
            mul_bounds(0.0, 0.0, f32::NEG_INFINITY, f32::INFINITY),
            (f32::NEG_INFINITY, f32::INFINITY)
        );
        // Integration: mul by +inf of a [0, 1] gradient keeps full bounds, so a
        // wrapping range_choice cannot prune on interval evidence.
        let df = compile(&range_choice(
            json!({
                "type": "mul",
                "left": gradient("x", 0.0, 1.0),
                "right": {"type": "reciprocal", "input": 0.0},
            }),
            -100.0,
            100.0,
            1.0,
            2.0,
        ));
        assert_eq!(df.graph_reduction_stats().range_choice_to_in_range, 0);
        assert_eq!(df.graph_reduction_stats().range_choice_to_out_of_range, 0);
        assert!(matches!(df.node(df.root()), Node::RangeChoice { .. }));
    }

    #[test]
    fn interval_select_singleton_and_degenerate_thresholds() {
        // Empty thresholds: the input can only ever select function 0, so the
        // select folds to it (the NaN tail rule is moot — there is only the tail).
        let df = compile(&json!({
            "type": "interval_select",
            "input": {"type": "sqrt", "input": gradient("x", -4.0, 4.0)},
            "thresholds": [],
            "functions": [42.0],
        }));
        assert_eq!(df.graph_reduction_stats().interval_select_to_function, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if *v == 42.0));
        assert_eq!(eval(&df, 0, 0, 0), 42.0);
        assert_eq!(eval(&df, 10, 0, 0), 42.0);

        // A single threshold above the input bounds folds to function 0.
        let df = compile(&json!({
            "type": "interval_select",
            "input": gradient("x", -4.0, 4.0),
            "thresholds": [100.0],
            "functions": [7.0, 9.0],
        }));
        assert_eq!(df.graph_reduction_stats().interval_select_to_function, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if *v == 7.0));
        assert_eq!(eval(&df, 0, 0, 0), 7.0);
        assert_eq!(eval(&df, 10, 0, 0), 7.0);

        // …but NOT when the input can be NaN: NaN selects the last function,
        // which stays reachable, so the select must survive.
        let df = compile(&json!({
            "type": "interval_select",
            "input": {"type": "sqrt", "input": gradient("x", -4.0, 4.0)},
            "thresholds": [100.0],
            "functions": [7.0, 9.0],
        }));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.interval_select_to_function, 0);
        assert_eq!(stats.interval_select_thresholds_dropped, 0);
        assert!(matches!(df.node(df.root()), Node::IntervalSelect { .. }));
        assert_eq!(eval(&df, 10, 0, 0), 7.0);
        assert_eq!(eval(&df, 0, 0, 0), 9.0);

        // A NaN-capable input that can only reach the tail still folds.
        let df = compile(&json!({
            "type": "interval_select",
            "input": {"type": "sqrt", "input": gradient("x", -4.0, 4.0)},
            "thresholds": [-100.0],
            "functions": [7.0, 9.0],
        }));
        assert_eq!(df.graph_reduction_stats().interval_select_to_function, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if *v == 9.0));
        assert_eq!(eval(&df, 0, 0, 0), 9.0);

        // Non-ascending thresholds: trimming is disabled wholesale — the
        // selection order `position(v < t)` no longer partitions the line, so
        // the node must survive untouched.
        let df = compile(&json!({
            "type": "interval_select",
            "input": gradient("x", -4.0, 4.0),
            "thresholds": [10.0, 5.0],
            "functions": [1.0, 2.0, 3.0],
        }));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.interval_select_to_function, 0);
        assert_eq!(stats.interval_select_thresholds_dropped, 0);
        assert!(matches!(df.node(df.root()), Node::IntervalSelect { .. }));

        // A NaN threshold is unreachable via JSON (serde_json has no NaN), but
        // the kept-range helper must still bail to keep-everything — including
        // the singleton `[NaN]` case where a `windows` check is vacuous and
        // the wrong function would otherwise win.
        assert_eq!(interval_select_kept_range(-1.0, 1.0, false, &[f32::NAN]), (0, 1));
        assert_eq!(interval_select_kept_range(-1.0, 1.0, true, &[f32::NAN]), (0, 1));
        assert_eq!(
            interval_select_kept_range(-100.0, 100.0, false, &[10.0, f32::NAN]),
            (0, 2)
        );
    }

    #[test]
    fn lerp_and_infinite_branch_nan_hardening() {
        // lerp(a, inf, finite): interior alpha hits `inf - inf`, so the node is
        // may-NaN and a downstream range_choice cannot prune to the in branch.
        // (serde_json can't carry ±inf/NaN literals; `reciprocal(0)` folds to a
        // `+inf` constant at compile time.)
        let lerp = json!({
            "type": "lerp",
            "alpha": gradient("x", 0.0, 1.0),
            "first": {"type": "reciprocal", "input": 0.0},
            "second": 5.0,
        });
        // The bare lerp genuinely NaNs at interior alpha (x = 5 → alpha 0.5 →
        // inf + 0.5·(5 - inf) = inf - inf), while alpha == 0 returns `first`.
        let bare = compile(&lerp);
        assert!(eval(&bare, 5, 0, 0).is_nan());
        assert_eq!(eval(&bare, 0, 0, 0), f32::INFINITY);
        // An unbounded alpha is itself a NaN source (`inf * 0` when both
        // branches agree), even with finite, never-NaN branches.
        let grad_x = gradient("x", -1.0, 1.0);
        let df = compile(&json!({
            "type": "lerp",
            "alpha": {"type": "reciprocal", "input": 0.0},
            "first": grad_x.clone(),
            "second": grad_x,
        }));
        assert!(eval(&df, 5, 0, 0).is_nan());
        assert!(df.may_be_nan(df.root()), "unbounded lerp alpha must flag may-nan");
        let df = compile(&range_choice(lerp, -100.0, 100.0, 1.0, 2.0));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.range_choice_to_in_range, 0);
        assert_eq!(stats.range_choice_to_out_of_range, 0);
        assert!(matches!(df.node(df.root()), Node::RangeChoice { .. }));
        // Through the choice, the NaN selects the out branch — never the in one.
        assert_eq!(eval(&df, 5, 0, 0), 2.0);

        // lerp with alpha fixed at 0 returns `first` untouched: an infinite
        // `second` never flows through the lerp body, so it adds no NaN source.
        let df = compile(&range_choice(
            json!({
                "type": "lerp",
                "alpha": 0.0,
                "first": gradient("x", -1.0, 1.0),
                "second": {"type": "reciprocal", "input": 0.0},
            }),
            -10.0,
            10.0,
            1.0,
            2.0,
        ));
        // alpha == 0.0 folds the lerp to `first` outright.
        assert_eq!(df.graph_reduction_stats().range_choice_to_in_range, 1);
        assert!(matches!(df.node(df.root()), Node::Constant(v) if *v == 1.0));

        // A noise node whose shift can be ±inf marks may-NaN (`x*scale + inf`
        // feeds `inf` into the noise stack's wrap, whose `inf - inf` is NaN):
        // a wrapping range_choice keeps both branches.
        let df = compile_with_noise(&range_choice(
            json!({
                "type": "noise",
                "noise": "minecraft:offset",
                "xz_scale": 1.0,
                "y_scale": 0.0,
                "shift_x": {"type": "reciprocal", "input": 0.0},
            }),
            -100.0,
            100.0,
            1.0,
            2.0,
        ));
        assert_eq!(df.graph_reduction_stats().range_choice_to_in_range, 0);
        assert_eq!(df.graph_reduction_stats().range_choice_to_out_of_range, 0);
        assert!(matches!(df.node(df.root()), Node::RangeChoice { .. }));
    }

    #[test]
    fn spline_degenerate_points_fail_conservative() {
        // Non-ascending locations: bounds go to the full range and the node is
        // may-NaN, so a wrapping range_choice cannot prune to either branch on
        // interval evidence. (Values differ so the constant fold can't fire —
        // a same-valued spline legitimately folds to that constant regardless
        // of ordering.)
        let spline = |locations: [f64; 2]| {
            json!({
                "type": "spline",
                "spline": {
                    "coordinate": gradient("x", 0.0, 1.0),
                    "points": [
                        {"location": locations[0], "derivative": 0.0, "value": 1.0},
                        {"location": locations[1], "derivative": 0.0, "value": 2.0},
                    ],
                }
            })
        };
        let df = compile(&range_choice(spline([1.0, 0.0]), -100.0, 100.0, 1.0, 2.0));
        let stats = df.graph_reduction_stats();
        assert_eq!(stats.range_choice_to_in_range, 0);
        assert_eq!(stats.range_choice_to_out_of_range, 0);
        assert!(matches!(df.node(df.root()), Node::RangeChoice { .. }));
        // Trimming is disabled for unsorted headers: both points stay.
        let df2 = compile(&spline([1.0, 0.0]));
        assert!(matches!(
            df2.node(df2.root()),
            Node::Spline(s) if s.headers[0].len == 2
        ));

        // Infinite locations are unreachable via JSON (serde_json has no ±inf),
        // so exercise the helpers directly: an infinite-width segment makes
        // the Hermite body NaN even when every value agrees, so the constant
        // fold must not fire, trimming stays disabled, and may-NaN is flagged.
        let inf_spline = FlatSpline {
            headers: vec![FlatSplineHeader {
                coordinate: 0,
                offset: 0,
                len: 2,
            }]
            .into_boxed_slice(),
            locations: vec![0.0, f32::INFINITY].into_boxed_slice(),
            derivatives: vec![0.0, 0.0].into_boxed_slice(),
            values: vec![
                FlatSplineVal::Constant(3.0),
                FlatSplineVal::Constant(3.0),
            ]
            .into_boxed_slice(),
        };
        assert_eq!(spline_constant_bits(&inf_spline, 0, 0), None);
        assert_eq!(
            spline_keep_ranges(&inf_spline, &[0.0], &[1.0], &[false]),
            vec![(0, 1)]
        );
        assert!(spline_may_nan(&inf_spline, &[false], &[0.0], &[1.0]));
        assert_eq!(
            spline_bounds(&inf_spline, &[0.0], &[1.0]),
            (f32::NEG_INFINITY, f32::INFINITY)
        );
        // Descending locations likewise block the constant fold.
        let desc_spline = FlatSpline {
            headers: vec![FlatSplineHeader {
                coordinate: 0,
                offset: 0,
                len: 2,
            }]
            .into_boxed_slice(),
            locations: vec![1.0, 0.0].into_boxed_slice(),
            derivatives: vec![0.0, 0.0].into_boxed_slice(),
            values: vec![
                FlatSplineVal::Constant(3.0),
                FlatSplineVal::Constant(3.0),
            ]
            .into_boxed_slice(),
        };
        assert_eq!(spline_constant_bits(&desc_spline, 0, 0), None);

        // An unbounded coordinate (blend_offset is ±inf) disables suffix
        // trimming as well: a may-NaN/unbounded coordinate can land anywhere.
        let df = compile(&json!({
            "type": "spline",
            "spline": {
                "coordinate": {"type": "blend_offset"},
                "points": [
                    {"location": -1.0, "derivative": 0.0, "value": 5.0},
                    {"location": 0.0, "derivative": 0.0, "value": 6.0},
                    {"location": 1.0, "derivative": 0.0, "value": 7.0},
                ],
            }
        }));
        assert_eq!(df.graph_reduction_stats().spline_points_dropped, 0);
        assert!(matches!(df.node(df.root()), Node::Spline(_)));
    }

    #[test]
    fn blend_nodes_depend_on_xz_not_y() {
        // BlendAlpha/BlendOffset read the chunk's blend samples at the block
        // column `(x, z)` (`Blender`): they must be X/Z-dependent so Y-invariant
        // batching never hoists them, but provably Y-independent.
        for ty in ["blend_alpha", "blend_offset"] {
            let df = compile(&json!({"type": ty}));
            let root = df.root();
            assert!(df.depends_on_axis(root, Axis::X), "{ty}");
            assert!(df.depends_on_axis(root, Axis::Z), "{ty}");
            assert!(!df.depends_on_axis(root, Axis::Y), "{ty}");
            assert!(df.is_y_independent(), "{ty}");
            // The no-blender point value is still the vanilla fallback.
            assert_eq!(eval(&df, 3, 99, 7), if ty == "blend_alpha" { 1.0 } else { 0.0 });
        }
        // A parent wrapping a blend node inherits X/Z, never Y.
        let df = compile(&json!({
            "type": "add",
            "left": {"type": "blend_alpha"},
            "right": {"type": "blend_offset"},
        }));
        let root = df.root();
        assert!(df.depends_on_axis(root, Axis::X));
        assert!(df.depends_on_axis(root, Axis::Z));
        assert!(df.is_y_independent());
    }

    #[test]
    fn stored_bounds_are_sanitized_and_widened() {
        // A finite constant's stored interval strictly contains the value (widened) —
        // and stays within a few ulps of it.
        let df = compile(&json!(5.0));
        let root = df.root();
        let (lo, hi) = (df.min_value(root), df.max_value(root));
        assert!(lo < 5.0 && hi > 5.0, "({lo}, {hi})");
        assert!(5.0 - lo < 1e-5 && hi - 5.0 < 1e-5, "({lo}, {hi})");

        // sqrt(-1) folds to a NaN constant; its bounds sanitize to the full range,
        // never to a finite interval that would mislead a pruning decision.
        let df = compile(&json!({"type": "sqrt", "input": -1.0}));
        let root = df.root();
        assert_eq!(df.min_value(root), f32::NEG_INFINITY);
        assert_eq!(df.max_value(root), f32::INFINITY);
        assert!(eval(&df, 0, 0, 0).is_nan());

        // pow with a constant exponent gets real bounds; a variable exponent is ±inf.
        let df = compile(&json!({
            "type": "pow", "base": gradient("x", 0.0, 2.0), "exponent": 2.0
        }));
        let root = df.root();
        assert!(df.max_value(root) >= 4.0, "hi={}", df.max_value(root));
        assert!(df.min_value(root) <= 0.0, "lo={}", df.min_value(root));
        assert_eq!(eval(&df, 10, 0, 0), 4.0);

        let df = compile(&json!({
            "type": "pow", "base": gradient("x", 0.0, 2.0), "exponent": gradient("x", 0.0, 2.0)
        }));
        assert_eq!(df.max_value(df.root()), f32::INFINITY);
    }
}
