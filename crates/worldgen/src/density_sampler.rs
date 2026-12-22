//! Chunk-local point sampling. Retain the point evaluator's arithmetic while
//! reusing cache-marker values, interpolation corners and Y-invariant columns.

use rustc_hash::FxHashMap;

use crate::density::{
    Axis, BinaryKind, DensityFunction, FunctionContext, Node, TilingMode, UnaryKind,
};

/// Direction of a node's value as Y varies at fixed `(x, z)`, classified
/// structurally from `depends_on_axis` (mirrors the `NoiseChunk` bulk
/// plan): used to derive exact positive-Y bands for monotone inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SamplerYDir {
    None,
    Inc,
    Dec,
    Const,
    Any,
}

fn sampler_ydir_flip(d: SamplerYDir) -> SamplerYDir {
    match d {
        SamplerYDir::Inc => SamplerYDir::Dec,
        SamplerYDir::Dec => SamplerYDir::Inc,
        other => other,
    }
}

fn sampler_ydir_combine(a: SamplerYDir, b: SamplerYDir) -> SamplerYDir {
    match (a, b) {
        (SamplerYDir::Const, other) | (other, SamplerYDir::Const) => other,
        (SamplerYDir::Inc, SamplerYDir::Inc) => SamplerYDir::Inc,
        (SamplerYDir::Dec, SamplerYDir::Dec) => SamplerYDir::Dec,
        _ => SamplerYDir::None,
    }
}

/// Children of `node` in `out` (at most 4); `IntervalSelect` functions and
/// spline coordinates are handled by callers directly. `usize::MAX` marks
/// those two shapes.
fn sampler_small_children(node: &Node, out: &mut [u32; 4]) -> usize {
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

fn sampler_y_dirs(function: &DensityFunction) -> Vec<SamplerYDir> {
    let n = function.node_count();
    let mut dir = vec![SamplerYDir::None; n];
    let mut mono_finite = vec![false; n];
    for i in 0..n {
        let idx = i as u32;
        let node = function.node(idx);
        // Provably-finite guard (mirrors the `NoiseChunk` bulk plan):
        // finite compiler bounds, never NaN, hereditary over every child,
        // finite `BinaryConst` constants, and a bounded `Lerp` alpha.
        // `Min`/`Max` mask a NaN operand at the band's i32 extremes, so
        // finite extreme probes alone cannot license a binary search over
        // an interior that switches operands (e.g. `min(0 * (100 * big
        // ramp), 10)` is `10, 0, 10`). Finite subtrees keep their claims.
        let mut finite = function.min_value(idx).is_finite()
            && function.max_value(idx).is_finite()
            && !function.may_be_nan(idx);
        if let Node::BinaryConst(_, _, c, _) = node {
            if !c.is_finite() {
                finite = false;
            }
        }
        if let Node::Lerp { alpha, .. } = node {
            if !function.min_value(*alpha).is_finite()
                || !function.max_value(*alpha).is_finite()
            {
                finite = false;
            }
        }
        if finite {
            finite = match node {
                Node::IntervalSelect { input, functions, .. } => {
                    mono_finite[*input as usize]
                        && functions.iter().all(|&f| mono_finite[f as usize])
                }
                Node::Spline(sp) => sp
                    .headers
                    .iter()
                    .all(|h| mono_finite[h.coordinate as usize]),
                _ => {
                    let mut kk = [0u32; 4];
                    let c = sampler_small_children(node, &mut kk);
                    kk[..c].iter().all(|&ch| mono_finite[ch as usize])
                }
            };
        }
        mono_finite[i] = finite;
        dir[i] = if !function.depends_on_axis(idx, Axis::Y) {
            SamplerYDir::Const
        } else {
            match node {
                Node::Constant(_) => SamplerYDir::Const,
                Node::Gradient {
                    axis,
                    tiling,
                    from_coordinate,
                    to_coordinate,
                    from_value,
                    to_value,
                } => {
                    if *axis != Axis::Y {
                        SamplerYDir::Const
                    } else if *tiling == TilingMode::ClampToEdge
                        && *from_coordinate < *to_coordinate
                        && from_value.is_finite()
                        && to_value.is_finite()
                        && (to_value - from_value).is_finite()
                    {
                        if from_value < to_value {
                            SamplerYDir::Inc
                        } else if from_value > to_value {
                            SamplerYDir::Dec
                        } else {
                            SamplerYDir::Const
                        }
                    } else {
                        SamplerYDir::None
                    }
                }
                Node::Slice { axis, input, .. } => {
                    if *axis == Axis::Y {
                        SamplerYDir::Const
                    } else {
                        dir[*input as usize]
                    }
                }
                Node::Cache(input) => dir[*input as usize],
                Node::Unary(UnaryKind::Negate, a) => sampler_ydir_flip(dir[*a as usize]),
                Node::BinaryConst(kind, other, c, value_is_left) => {
                    let d = dir[*other as usize];
                    if !c.is_finite() {
                        SamplerYDir::None
                    } else {
                        match (kind, *value_is_left) {
                            (BinaryKind::Add, _) => d,
                            (BinaryKind::Sub, false) => d,
                            (BinaryKind::Sub, true) => sampler_ydir_flip(d),
                            (BinaryKind::Mul, _) => {
                                if *c == 0.0 {
                                    // `0 * x` is constant only for finite
                                    // `x`; `0 * inf`/`NaN` is NaN, and a
                                    // non-monotone `x` can be finite at both
                                    // extremes yet non-finite between them
                                    // (mirrors the `NoiseChunk` bulk plan).
                                    if d == SamplerYDir::None {
                                        SamplerYDir::None
                                    } else {
                                        SamplerYDir::Const
                                    }
                                } else if *c > 0.0 {
                                    d
                                } else {
                                    sampler_ydir_flip(d)
                                }
                            }
                            (BinaryKind::Div, false) => {
                                if *c == 0.0 {
                                    SamplerYDir::None
                                } else if *c > 0.0 {
                                    d
                                } else {
                                    sampler_ydir_flip(d)
                                }
                            }
                            (BinaryKind::Div, true) => SamplerYDir::None,
                            (BinaryKind::Min | BinaryKind::Max, _) => d,
                        }
                    }
                }
                Node::Binary(kind, a, b) => {
                    let (da, db) = (dir[*a as usize], dir[*b as usize]);
                    match kind {
                        BinaryKind::Add => sampler_ydir_combine(da, db),
                        BinaryKind::Sub => sampler_ydir_combine(da, sampler_ydir_flip(db)),
                        BinaryKind::Mul => {
                            // `Const * None` is not monotone (the old arm
                            // claimed `Any`): a non-monotone factor stays
                            // non-monotone under a non-zero constant scale,
                            // and zero maps non-finite interiors to NaN.
                            // Mirrors the `NoiseChunk` bulk plan.
                            match (da, db) {
                                (SamplerYDir::Const, SamplerYDir::Const) => {
                                    SamplerYDir::Const
                                }
                                (SamplerYDir::Const, SamplerYDir::Inc | SamplerYDir::Dec | SamplerYDir::Any)
                                | (SamplerYDir::Inc | SamplerYDir::Dec | SamplerYDir::Any, SamplerYDir::Const) => {
                                    SamplerYDir::Any
                                }
                                _ => SamplerYDir::None,
                            }
                        }
                        BinaryKind::Div => {
                            // `None / Const` is not monotone either; only a
                            // monotone numerator over a Y-constant
                            // denominator qualifies (`Any`).
                            match (da, db) {
                                (SamplerYDir::Const, SamplerYDir::Const) => {
                                    SamplerYDir::Const
                                }
                                (SamplerYDir::Inc | SamplerYDir::Dec | SamplerYDir::Any, SamplerYDir::Const) => {
                                    SamplerYDir::Any
                                }
                                _ => SamplerYDir::None,
                            }
                        }
                        BinaryKind::Min | BinaryKind::Max => sampler_ydir_combine(da, db),
                    }
                }
                Node::Clamp { input, min, max } => {
                    if min.is_finite() && max.is_finite() && min <= max {
                        dir[*input as usize]
                    } else {
                        SamplerYDir::None
                    }
                }
                _ => SamplerYDir::None,
            }
        };
        if !mono_finite[i] {
            dir[i] = SamplerYDir::None;
        }
    }
    dir
}

type Position = (i32, i32, i32);
type LerpMemo = (Position, [f32; 4], f32, f32);

/// Dense corners for power-of-two cell sizes. A slice or another parent
/// can sample the same node off-grid: those points keep the map path.
#[derive(Clone, Debug)]
struct CornerGrid {
    shifts: [u32; 2],
    origin: Position,
    size: [usize; 3],
    values: Vec<f32>,
    overflow: FxHashMap<Position, f32>,
}

impl CornerGrid {
    fn new(shifts: [u32; 2]) -> Self {
        Self { shifts, origin: (0, 0, 0), size: [0; 3], values: Vec::new(), overflow: FxHashMap::default() }
    }

    fn reset(&mut self, min: Position, height: i32) {
        let [xz, y] = self.shifts;
        let (low_x, low_y, low_z) = ((1 << xz) - 1, (1 << y) - 1, (1 << xz) - 1);
        self.origin = (min.0 & !low_x, min.1 & !low_y, min.2 & !low_z);
        self.size = [
            (((min.0 & low_x) as usize + 15) >> xz) + 2,
            (((min.1 & low_y) as usize + height.saturating_sub(1).max(0) as usize) >> y) + 2,
            (((min.2 & low_z) as usize + 15) >> xz) + 2,
        ];
        self.values.clear();
        self.overflow.clear();
    }

    fn index(&self, p: Position) -> Option<usize> {
        let [xz, y] = self.shifts;
        let dx = p.0.checked_sub(self.origin.0)?;
        let dy = p.1.checked_sub(self.origin.1)?;
        let dz = p.2.checked_sub(self.origin.2)?;
        if (dx | dz) & ((1 << xz) - 1) != 0 || dy & ((1 << y) - 1) != 0 {
            return None;
        }
        let (ix, iy, iz) = ((dx >> xz) as usize, (dy >> y) as usize, (dz >> xz) as usize);
        let [nx, ny, nz] = self.size;
        (ix < nx && iy < ny && iz < nz).then(|| (iz * nx + ix) * ny + iy)
    }

    fn get(&self, p: Position) -> Option<f32> {
        if let Some(i) = self.index(p) {
            self.values.get(i).copied().filter(|v| !v.is_nan())
        } else {
            self.overflow.get(&p).copied()
        }
    }

    fn insert(&mut self, p: Position, value: f32) {
        if let Some(i) = self.index(p) {
            if self.values.is_empty() {
                self.values.resize(self.size.iter().product(), f32::NAN);
            }
            self.values[i] = value;
        } else {
            self.overflow.insert(p, value);
        }
    }
}

#[derive(Clone, Debug)]
enum SampleCache {
    Point(Option<(Position, f32)>),
    Corners(FxHashMap<Position, f32>),
    UniformY(Option<(Position, f32)>),
    Grid(Box<CornerGrid>),
    Lerps(Option<LerpMemo>),
}

#[cfg(feature = "vanilla-aot")]
#[derive(Clone, Debug)]
struct OreVeinAotState {
    noises: std::sync::Arc<crate::random_state::OverworldAotNoises>,
    sampler: worldgen_vanilla_aot::OreVeinAotSampler,
}

/// Runtime zero-asset fast evaluator for vanilla-shaped `ore_vein/{copper,iron}_density`
/// density graphs, matched purely by inspecting `DensityFunction::nodes` at runtime
/// (zero build-time Mojang assets; 100% EULA compliant and bit-exact to `sample_node`).
#[derive(Clone, Debug)]
struct RuntimeOreVeinFast {
    is_iron: bool,
    y_min: f32,
    y_max: f32,
    y_clamp_lo: i32,
    y_clamp_hi: i32,
    toggle_y_min: f32,
    toggle_y_max: f32,
    toggle_noise: u32,
    toggle_scale: f64,
    vein_a_noise: u32,
    vein_b_noise: u32,
    vein_scale: f64,
    toggle_grid: CornerGrid,
    toggle_lerp: Option<LerpMemo>,
    vein_a_grid: CornerGrid,
    vein_a_lerp: Option<LerpMemo>,
    vein_b_grid: CornerGrid,
    vein_b_lerp: Option<LerpMemo>,
}

impl RuntimeOreVeinFast {
    fn reset(&mut self, origin: Position, height: i32) {
        self.toggle_grid.reset(origin, height);
        self.toggle_lerp = None;
        self.vein_a_grid.reset(origin, height);
        self.vein_a_lerp = None;
        self.vein_b_grid.reset(origin, height);
        self.vein_b_lerp = None;
    }

    /// Populate every in-band Y-corner of `(cx, *, cz)` in `grid` in one SIMD
    /// `NoiseStack::get_column` batch (`EG7`: replaces 7–9 scalar `get()` calls per
    /// column with a single AVX2/AVX-512 column evaluation).
    fn fill_grid_column(
        grid: &mut CornerGrid,
        df: &DensityFunction,
        noise_idx: u32,
        scale: f64,
        cx: i32,
        cz: i32,
        ty_min: f32,
        ty_max: f32,
        lo_c: i32,
        hi_c: i32,
        out_of_band_val: f32,
    ) {
        let [xz, y_shift] = grid.shifts;
        let dx = match cx.checked_sub(grid.origin.0) {
            Some(v) if (v & ((1 << xz) - 1)) == 0 => v,
            _ => return,
        };
        let dz = match cz.checked_sub(grid.origin.2) {
            Some(v) if (v & ((1 << xz) - 1)) == 0 => v,
            _ => return,
        };
        let ix = (dx >> xz) as usize;
        let iz = (dz >> xz) as usize;
        let [nx, ny, nz] = grid.size;
        if ix >= nx || iz >= nz || ny == 0 {
            return;
        }
        if grid.values.is_empty() {
            grid.values.resize(nx * ny * nz, f32::NAN);
        }
        let col_base = (iz * nx + ix) * ny;
        let step_y = 1i32 << y_shift;
        let mut active_iy = [0u16; 64];
        let mut active_ys = [0.0f64; 64];
        let mut active_len = 0usize;
        for iy in 0..ny {
            let cy = grid.origin.1 + (iy as i32) * step_y;
            let cyf = cy.clamp(lo_c, hi_c) as f32;
            if cyf >= ty_min && cyf < ty_max {
                if active_len < 64 {
                    active_iy[active_len] = iy as u16;
                    active_ys[active_len] = cy as f64 * scale;
                    active_len += 1;
                } else {
                    grid.values[col_base + iy] = df.noise_stack(noise_idx).get(
                        cx as f64 * scale,
                        cy as f64 * scale,
                        cz as f64 * scale,
                    );
                }
            } else {
                grid.values[col_base + iy] = out_of_band_val;
            }
        }
        if active_len > 0 {
            let mut out = [0.0f32; 64];
            df.noise_stack(noise_idx).get_column_ys(
                cx as f64 * scale,
                cz as f64 * scale,
                &active_ys[..active_len],
                &mut out[..active_len],
            );
            for k in 0..active_len {
                grid.values[col_base + active_iy[k] as usize] = out[k];
            }
        }
    }

    #[inline(always)]
    fn sample_interp_4x8_batched(
        grid: &mut CornerGrid,
        lerp_memo: &mut Option<LerpMemo>,
        df: &DensityFunction,
        noise_idx: u32,
        scale: f64,
        ty_min: f32,
        ty_max: f32,
        lo_c: i32,
        hi_c: i32,
        out_of_band_val: f32,
        x: i32,
        y: i32,
        z: i32,
    ) -> f32 {
        let corner = |grid: &mut CornerGrid, cx: i32, cy: i32, cz: i32| -> f32 {
            if let Some(v) = grid.get((cx, cy, cz)) {
                return v;
            }
            Self::fill_grid_column(
                grid,
                df,
                noise_idx,
                scale,
                cx,
                cz,
                ty_min,
                ty_max,
                lo_c,
                hi_c,
                out_of_band_val,
            );
            if let Some(v) = grid.get((cx, cy, cz)) {
                return v;
            }
            let cyf = cy.clamp(lo_c, hi_c) as f32;
            let v = if cyf >= ty_min && cyf < ty_max {
                df.noise_stack(noise_idx)
                    .get(cx as f64 * scale, cy as f64 * scale, cz as f64 * scale)
            } else {
                out_of_band_val
            };
            grid.insert((cx, cy, cz), v);
            v
        };
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return corner(grid, x, y, z);
        }
        let (x0, y0, z0) = (x - rx, y - ry, z - rz);
        let key = (x, y0, z0);
        let [v00, v10, v01, v11] = match *lerp_memo {
            Some((old, vals, _, _)) if old == key => vals,
            _ => {
                let ax = rx as f32 * 0.25f32;
                let c000 = corner(grid, x0, y0, z0);
                let c100 = corner(grid, x0 + 4, y0, z0);
                let c010 = corner(grid, x0, y0 + 8, z0);
                let c110 = corner(grid, x0 + 4, y0 + 8, z0);
                let c001 = corner(grid, x0, y0, z0 + 4);
                let c101 = corner(grid, x0 + 4, y0, z0 + 4);
                let c011 = corner(grid, x0, y0 + 8, z0 + 4);
                let c111 = corner(grid, x0 + 4, y0 + 8, z0 + 4);
                let vals = [
                    crate::mth::lerp_f32(ax, c000, c100),
                    crate::mth::lerp_f32(ax, c010, c110),
                    crate::mth::lerp_f32(ax, c001, c101),
                    crate::mth::lerp_f32(ax, c011, c111),
                ];
                let lo = vals[0].min(vals[1]).min(vals[2].min(vals[3]));
                let hi = vals[0].max(vals[1]).max(vals[2].max(vals[3]));
                *lerp_memo = Some((key, vals, lo, hi));
                vals
            }
        };
        let ay = ry as f32 * 0.125f32;
        let az = rz as f32 * 0.25f32;
        crate::mth::lerp_f32(
            az,
            crate::mth::lerp_f32(ay, v00, v10),
            crate::mth::lerp_f32(ay, v01, v11),
        )
    }

    /// Conservative check whether ANY block in the 8-block Y cell `[y0, y0 + 8)`
    /// (`y0 = y & !7`) at `(x, z)` can produce a positive ore-vein density (`EG6`).
    /// Returns `false` only when guaranteed negative for all 8 Y levels (strict
    /// convex-hull toggle bound with margin for IEEE-754 lerp rounding).
    #[inline]
    fn cell_can_have_vein(&mut self, df: &DensityFunction, x: i32, y0: i32, z: i32) -> bool {
        debug_assert_eq!(y0 & 7, 0);
        let y_lo_f = y0.clamp(self.y_clamp_lo, self.y_clamp_hi) as f32;
        let y_hi_f = (y0 + 7).clamp(self.y_clamp_lo, self.y_clamp_hi) as f32;
        if y_hi_f < self.y_min || y_lo_f >= self.y_max {
            return false;
        }
        let (rx, rz) = (x & 3, z & 3);
        let (_x0, z0) = (x - rx, z - rz);
        let key = (x, y0, z0);
        let (lo, hi) = match self.toggle_lerp {
            Some((old, _, lo, hi)) if old == key => (lo, hi),
            _ => {
                // Force-populate `toggle_lerp` via `y0 + 1` (guaranteed non-corner so
                // `toggle_lerp` caches all 4 X-interpolated edges for `[y0, y0 + 8)`).
                let _ = Self::sample_interp_4x8_batched(
                    &mut self.toggle_grid,
                    &mut self.toggle_lerp,
                    df,
                    self.toggle_noise,
                    self.toggle_scale,
                    self.toggle_y_min,
                    self.toggle_y_max,
                    self.y_clamp_lo,
                    self.y_clamp_hi,
                    0.0f32,
                    x,
                    y0 + 1,
                    z,
                );
                match self.toggle_lerp {
                    Some((old, _, lo, hi)) if old == key => (lo, hi),
                    _ => return true,
                }
            }
        };
        if !self.is_iron {
            hi >= 0.399f32
        } else {
            lo <= -0.399f32
        }
    }

    #[inline(always)]
    fn cached_toggle_bounds(&self, x: i32, y: i32, z: i32) -> Option<(f32, f32)> {
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return None;
        }
        let key = (x, y - ry, z - rz);
        match self.toggle_lerp {
            Some((old, _, lo, hi)) if old == key => Some((lo, hi)),
            _ => None,
        }
    }

    #[inline(always)]
    fn sample(&mut self, df: &DensityFunction, x: i32, y: i32, z: i32) -> f32 {
        let yf = y.clamp(self.y_clamp_lo, self.y_clamp_hi) as f32;
        if !(yf >= self.y_min && yf < self.y_max) {
            return -1.0f32;
        }
        if let Some((lo, hi)) = self.cached_toggle_bounds(x, y, z) {
            if (!self.is_iron && hi < 0.399f32) || (self.is_iron && lo > -0.399f32) {
                return -1.0f32;
            }
        }
        let t = Self::sample_interp_4x8_batched(
            &mut self.toggle_grid,
            &mut self.toggle_lerp,
            df,
            self.toggle_noise,
            self.toggle_scale,
            self.toggle_y_min,
            self.toggle_y_max,
            self.y_clamp_lo,
            self.y_clamp_hi,
            0.0f32,
            x,
            y,
            z,
        );
        if t >= -0.4f32 && t < 0.4f32 {
            return -1.0f32;
        }
        let edge = crate::mth::clamp_f32((self.y_max - yf).min(yf - self.y_min), 0.0f32, 20.0f32);
        let mul = if edge == 0.0f32 { 0.0f32 } else { edge * 0.01f32 };
        let signed_t = if self.is_iron { -t } else { t };
        let score = (signed_t - 0.4f32) + (mul + -0.2f32);
        if !(score >= 0.0f32 && score < 1_000_000.0f32) {
            return -1.0f32;
        }
        let a = Self::sample_interp_4x8_batched(
            &mut self.vein_a_grid,
            &mut self.vein_a_lerp,
            df,
            self.vein_a_noise,
            self.vein_scale,
            self.toggle_y_min,
            self.toggle_y_max,
            self.y_clamp_lo,
            self.y_clamp_hi,
            1.0f32,
            x,
            y,
            z,
        )
        .abs();
        if 0.08f32 - a < 0.0f32 {
            return -1.0f32;
        }
        let b = Self::sample_interp_4x8_batched(
            &mut self.vein_b_grid,
            &mut self.vein_b_lerp,
            df,
            self.vein_b_noise,
            self.vein_scale,
            self.toggle_y_min,
            self.toggle_y_max,
            self.y_clamp_lo,
            self.y_clamp_hi,
            1.0f32,
            x,
            y,
            z,
        )
        .abs();
        let m = 0.08f32 - a.max(b);
        if m >= 0.0f32 && m < 1_000_000.0f32 {
            0.7f32
        } else {
            -1.0f32
        }
    }

    /// Structurally match `overworld/ore_vein/{copper,iron}_density` directly from the runtime
    /// `DensityFunction` AST (zero build-time assets). Returns `None` for any customized datapack.
    fn try_match(df: &DensityFunction) -> Option<Self> {
        use crate::density::{BinaryKind, UnaryKind};
        fn peel_cache(df: &DensityFunction, mut idx: u32) -> u32 {
            while let Node::Cache(inner) = *df.node(idx) {
                idx = inner;
            }
            idx
        }
        fn match_y_grad(df: &DensityFunction, idx: u32) -> Option<(i32, i32)> {
            let Node::Gradient {
                axis: Axis::Y,
                tiling: TilingMode::ClampToEdge,
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
            } = *df.node(peel_cache(df, idx))
            else {
                return None;
            };
            if from_value == from_coordinate as f32 && to_value == to_coordinate as f32 {
                Some((from_coordinate, to_coordinate))
            } else {
                None
            }
        }
        fn match_interp_range_noise(
            df: &DensityFunction,
            idx: u32,
            expected_out: f32,
        ) -> Option<(u32, f64, f32, f32, i32, i32)> {
            let Node::Interpolated {
                input,
                cell_size_xz: 4,
                cell_size_y: 8,
            } = *df.node(peel_cache(df, idx))
            else {
                return None;
            };
            let Node::RangeChoice {
                input: y_in,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } = *df.node(peel_cache(df, input))
            else {
                return None;
            };
            if !matches!(*df.node(peel_cache(df, when_out_of_range)), Node::Constant(c) if c == expected_out) {
                return None;
            }
            let (lo_c, hi_c) = match_y_grad(df, y_in)?;
            let Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } = *df.node(peel_cache(df, when_in_range))
            else {
                return None;
            };
            if xz_scale != y_scale {
                return None;
            }
            Some((noise, xz_scale, min_inclusive, max_exclusive, lo_c, hi_c))
        }

        // Outer Y gate: RangeChoice(Y, y_min..y_max, mid_gate, -1.0)
        // Vanilla 26.4 nests `mask_gate` outside `score_gate`, while custom graphs may
        // order them either way; both are equivalent because both return `-1.0` when out of range.
        let Node::RangeChoice {
            input: outer_y,
            min_inclusive: y_min,
            max_exclusive: y_max,
            when_in_range: mid_gate,
            when_out_of_range: outer_out,
        } = *df.node(peel_cache(df, df.root()))
        else {
            return None;
        };
        if !matches!(*df.node(peel_cache(df, outer_out)), Node::Constant(c) if c == -1.0f32) {
            return None;
        }
        let (y_clamp_lo, y_clamp_hi) = match_y_grad(df, outer_y)?;

        // Middle gate: RangeChoice(mid_input, 0.0..1_000_000.0, inner_gate, -1.0)
        let Node::RangeChoice {
            input: mid_input,
            min_inclusive: mid_min,
            max_exclusive: mid_max,
            when_in_range: inner_gate,
            when_out_of_range: mid_out,
        } = *df.node(peel_cache(df, mid_gate))
        else {
            return None;
        };
        if mid_min != 0.0f32
            || mid_max != 1_000_000.0f32
            || !matches!(*df.node(peel_cache(df, mid_out)), Node::Constant(c) if c == -1.0f32)
        {
            return None;
        }

        // Inner gate: RangeChoice(inner_input, 0.0..1_000_000.0, 0.7, -1.0)
        let Node::RangeChoice {
            input: inner_input,
            min_inclusive: in_min,
            max_exclusive: in_max,
            when_in_range: in_yes,
            when_out_of_range: in_no,
        } = *df.node(peel_cache(df, inner_gate))
        else {
            return None;
        };
        if in_min != 0.0f32
            || in_max != 1_000_000.0f32
            || !matches!(*df.node(peel_cache(df, in_yes)), Node::Constant(c) if c == 0.7f32)
            || !matches!(*df.node(peel_cache(df, in_no)), Node::Constant(c) if c == -1.0f32)
        {
            return None;
        }

        // Determine which of (mid_input, inner_input) is `mask` vs `score`.
        let (mask_node, score_node) = match *df.node(peel_cache(df, mid_input)) {
            Node::RangeChoice { .. } => (mid_input, inner_input),
            _ => (inner_input, mid_input),
        };

        // score = (signed_t - 0.4) + (clamp(min(y_max - y, y - y_min), 0, 20) * 0.01 + -0.2)
        let Node::Binary(BinaryKind::Add, lhs, rhs) = *df.node(peel_cache(df, score_node)) else {
            return None;
        };
        // LHS: sub(toggle_or_neg, 0.4) or add(toggle_or_neg, -0.4)
        let toggle_expr = match *df.node(peel_cache(df, lhs)) {
            Node::BinaryConst(BinaryKind::Sub, inner, c, false) if c == 0.4f32 => inner,
            Node::BinaryConst(BinaryKind::Add, inner, c, false) if c == -0.4f32 => inner,
            _ => return None,
        };
        let (is_iron, toggle_node) = match *df.node(peel_cache(df, toggle_expr)) {
            Node::Unary(UnaryKind::Negate, inner) => (true, inner),
            _ => (false, toggle_expr),
        };
        let (toggle_noise, toggle_scale, toggle_y_min, toggle_y_max, t_lo, t_hi) =
            match_interp_range_noise(df, toggle_node, 0.0f32)?;
        if t_lo != y_clamp_lo || t_hi != y_clamp_hi {
            return None;
        }

        // Verify RHS edge fade: add(mul(clamp(min(y_max - y, y - y_min), 0, 20), 0.01), -0.2)
        let Node::BinaryConst(BinaryKind::Add, mul_node, c_off, false) =
            *df.node(peel_cache(df, rhs))
        else {
            return None;
        };
        if c_off != -0.2f32 {
            return None;
        }
        let Node::BinaryConst(BinaryKind::Mul, clamp_node, c_mul, false) =
            *df.node(peel_cache(df, mul_node))
        else {
            return None;
        };
        if c_mul != 0.01f32 {
            return None;
        }
        let Node::Clamp {
            input: min_node,
            min: 0.0,
            max: 20.0,
        } = *df.node(peel_cache(df, clamp_node))
        else {
            return None;
        };
        let Node::Binary(BinaryKind::Min, e1, e2) = *df.node(peel_cache(df, min_node)) else {
            return None;
        };
        let Node::BinaryConst(BinaryKind::Sub, e1_y, e1_c, true) = *df.node(peel_cache(df, e1))
        else {
            return None;
        };
        if e1_c != y_max || match_y_grad(df, e1_y) != Some((y_clamp_lo, y_clamp_hi)) {
            return None;
        }
        // `y - y_min` may be folded to `y` when `y_min == 0.0` or rewritten as `y + (-y_min)`.
        let e2_ok = match *df.node(peel_cache(df, e2)) {
            Node::BinaryConst(BinaryKind::Sub, e2_y, e2_c, false) if e2_c == y_min => {
                match_y_grad(df, e2_y) == Some((y_clamp_lo, y_clamp_hi))
            }
            Node::BinaryConst(BinaryKind::Add, e2_y, e2_c, false) if e2_c == -y_min => {
                match_y_grad(df, e2_y) == Some((y_clamp_lo, y_clamp_hi))
            }
            _ if y_min == 0.0f32 => match_y_grad(df, e2) == Some((y_clamp_lo, y_clamp_hi)),
            _ => false,
        };
        if !e2_ok {
            return None;
        }

        // mask = RangeChoice(toggle, -0.4..0.4, -1.0, 0.08 - max(abs(vein_a), abs(vein_b)))
        let Node::RangeChoice {
            input: mt_in,
            min_inclusive: mt_min,
            max_exclusive: mt_max,
            when_in_range: mt_in_r,
            when_out_of_range: mt_out_r,
        } = *df.node(peel_cache(df, mask_node))
        else {
            return None;
        };
        if mt_min != -0.4f32
            || mt_max != 0.4f32
            || !matches!(*df.node(peel_cache(df, mt_in_r)), Node::Constant(c) if c == -1.0f32)
        {
            return None;
        }
        let (mt_noise, mt_scale, mt_ymin, mt_ymax, _, _) =
            match_interp_range_noise(df, mt_in, 0.0f32)?;
        if mt_noise != toggle_noise
            || mt_scale != toggle_scale
            || mt_ymin != toggle_y_min
            || mt_ymax != toggle_y_max
        {
            return None;
        }
        let Node::BinaryConst(BinaryKind::Sub, max_ab, c08, true) =
            *df.node(peel_cache(df, mt_out_r))
        else {
            return None;
        };
        if c08 != 0.08f32 {
            return None;
        }
        let Node::Binary(BinaryKind::Max, abs_a, abs_b) = *df.node(peel_cache(df, max_ab)) else {
            return None;
        };
        let Node::Unary(UnaryKind::Abs, va_node) = *df.node(peel_cache(df, abs_a)) else {
            return None;
        };
        let Node::Unary(UnaryKind::Abs, vb_node) = *df.node(peel_cache(df, abs_b)) else {
            return None;
        };
        let (vein_a_noise, va_scale, va_ymin, va_ymax, va_lo, va_hi) =
            match_interp_range_noise(df, va_node, 1.0f32)?;
        let (vein_b_noise, vb_scale, vb_ymin, vb_ymax, vb_lo, vb_hi) =
            match_interp_range_noise(df, vb_node, 1.0f32)?;
        if va_scale != vb_scale
            || va_ymin != toggle_y_min
            || va_ymax != toggle_y_max
            || vb_ymin != toggle_y_min
            || vb_ymax != toggle_y_max
            || va_lo != y_clamp_lo
            || va_hi != y_clamp_hi
            || vb_lo != y_clamp_lo
            || vb_hi != y_clamp_hi
        {
            return None;
        }

        Some(Self {
            is_iron,
            y_min,
            y_max,
            y_clamp_lo,
            y_clamp_hi,
            toggle_y_min,
            toggle_y_max,
            toggle_noise,
            toggle_scale,
            vein_a_noise,
            vein_b_noise,
            vein_scale: va_scale,
            toggle_grid: CornerGrid::new([2, 3]),
            toggle_lerp: None,
            vein_a_grid: CornerGrid::new([2, 3]),
            vein_a_lerp: None,
            vein_b_grid: CornerGrid::new([2, 3]),
            vein_b_lerp: None,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PointDensitySampler {
    function: DensityFunction,
    slots: Vec<Option<usize>>,
    caches: Vec<SampleCache>,
    runtime_ore_vein: Option<Box<RuntimeOreVeinFast>>,
    #[cfg(feature = "vanilla-aot")]
    aot_ore_vein: Option<OreVeinAotState>,
}

impl PointDensitySampler {
    /// `CachingDensitySampler.sampleValue` and `SamplerContext.sampleValueCached`
    /// (`CachingDensitySampler`,
    /// `SamplerContext`):
    /// cache markers share a point value. Interpolation input grids are retained
    /// for the chunk instead of resampling eight corners at every stone block
    /// (`InterpolatedFunction`).
    /// Unlike a volume substitution, this memo leaves point-sample rounding intact.
    pub(crate) fn new(function: DensityFunction) -> Self {
        let mut slots = vec![None; function.node_count()];
        let mut caches = Vec::new();
        for i in 0..function.node_count() {
            if function.is_cache(i as u32) {
                slots[i] = Some(caches.len());
                caches.push(SampleCache::Point(None));
            }
        }
        for i in 0..function.node_count() {
            if let Some((_, _, input)) = function.interpolated(i as u32) {
                if let Some(slot) = slots[input as usize] {
                    caches[slot] = SampleCache::Corners(FxHashMap::default());
                } else {
                    slots[input as usize] = Some(caches.len());
                    caches.push(SampleCache::Corners(FxHashMap::default()));
                }
            }
        }
        // Selective axis-aware reuse: slotless expensive pure subtrees that
        // never depend on Y get the existing `UniformY` memo (the point
        // sampler normalizes such a node to `y = 0`, reusing one column
        // value down the whole Y scan). Subtrees containing an interpolated
        // or blend-density node are excluded so their stateful/corner
        // semantics are untouched, as are nodes that already own a slot.
        {
            let n = function.node_count();
            let mut bad = vec![false; n];
            let mut expensive = vec![false; n];
            let mut kids = [0u32; 4];
            for i in 0..n {
                let idx = i as u32;
                let node = function.node(idx);
                let mut child_flag = |flags: &[bool]| -> bool {
                    match node {
                        Node::IntervalSelect { input, functions, .. } => {
                            flags[*input as usize]
                                || functions.iter().any(|&f| flags[f as usize])
                        }
                        Node::Spline(sp) => {
                            sp.headers.iter().any(|h| flags[h.coordinate as usize])
                        }
                        _ => {
                            let c = sampler_small_children(node, &mut kids);
                            kids[..c].iter().any(|&ch| flags[ch as usize])
                        }
                    }
                };
                bad[i] = matches!(node, Node::Interpolated { .. } | Node::BlendDensity(_))
                    || child_flag(&bad);
                expensive[i] = matches!(
                    node,
                    Node::Noise { .. }
                        | Node::Shift { .. }
                        | Node::Spline(_)
                        | Node::OldBlendedNoise(_)
                        | Node::FindTopSurface { .. }
                        | Node::EndIsland(_)
                ) || child_flag(&expensive);
                if slots[i].is_none()
                    && !bad[i]
                    && expensive[i]
                    && !function.depends_on_axis(idx, Axis::Y)
                {
                    slots[i] = Some(caches.len());
                    caches.push(SampleCache::UniformY(None));
                }
            }
        }
        Self {
            function,
            slots,
            caches,
            runtime_ore_vein: None,
            #[cfg(feature = "vanilla-aot")]
            aot_ore_vein: None,
        }
    }

    pub(crate) fn for_surface(function: DensityFunction) -> Self {
        #[cfg(feature = "vanilla-aot")]
        if let Some((kind, noises)) = function.aot_ore_vein() {
            return Self {
                function,
                slots: Vec::new(),
                caches: Vec::new(),
                runtime_ore_vein: None,
                aot_ore_vein: Some(OreVeinAotState {
                    noises,
                    sampler: worldgen_vanilla_aot::OreVeinAotSampler::new(kind),
                }),
            };
        }
        if let Some(fast) = RuntimeOreVeinFast::try_match(&function) {
            return Self {
                function,
                slots: Vec::new(),
                caches: Vec::new(),
                runtime_ore_vein: Some(Box::new(fast)),
                #[cfg(feature = "vanilla-aot")]
                aot_ore_vein: None,
            };
        }
        let mut sampler = Self::new(function);
        for idx in 0..sampler.function.node_count() {
            let Some((xz, y, input)) = sampler.function.interpolated(idx as u32) else { continue };
            if xz <= 0 || y <= 0 || !(xz as u32).is_power_of_two() || !(y as u32).is_power_of_two() {
                continue;
            }
            let child = sampler.slots[input as usize].expect("interpolator input cache");
            if matches!(sampler.caches[child], SampleCache::Corners(_)) {
                sampler.caches[child] = SampleCache::Grid(Box::new(CornerGrid::new([
                    xz.trailing_zeros(), y.trailing_zeros(),
                ])));
            }
            // An interpolator that is itself a cached corner remains on
            // the generic evaluator: that node's corner memo takes precedence.
            if sampler.slots[idx].is_none() {
                sampler.slots[idx] = Some(sampler.caches.len());
                sampler.caches.push(SampleCache::Lerps(None));
            }
        }
        sampler
    }

    /// A direct range choice on an exact clamped Y ramp, with nonpositive
    /// output on the other branch. Unknown datapack expressions keep the
    /// ordinary evaluator rather than assuming the built-in vein windows.
    ///
    /// Cache wrappers around the choice/branches are peeled. Beyond the
    /// exact scale-1 ramp, any X/Z-independent Y-monotone input qualifies:
    /// its band edges are located by binary search over exact point values
    /// and verified at both edges before being returned.
    pub(crate) fn positive_y_band(&self) -> Option<std::ops::Range<i32>> {
        let df = &self.function;
        fn peel(df: &DensityFunction, mut idx: u32) -> u32 {
            while let Node::Cache(inner) = *df.node(idx) {
                idx = inner;
            }
            idx
        }
        let Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_out_of_range,
            ..
        } = *df.node(peel(df, df.root()))
        else {
            return None;
        };
        if !matches!(*df.node(peel(df, when_out_of_range)), Node::Constant(v) if v <= 0.0) {
            return None;
        }
        let input = peel(df, input);
        // Exact scale-1 ramp fast path.
        if let Node::Gradient {
            axis: Axis::Y,
            tiling: TilingMode::ClampToEdge,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } = *df.node(input)
        {
            // Keep both endpoints and the subtraction/sampled relative Y exact
            // as f32 integers and the gradient's scale exactly 1.0.
            const LIMIT: i32 = 1 << 23;
            if -LIMIT <= from_coordinate
                && from_coordinate < to_coordinate
                && to_coordinate <= LIMIT
                && from_value == from_coordinate as f32
                && to_value == to_coordinate as f32
                && from_value < min_inclusive
                && min_inclusive < max_exclusive
                && max_exclusive <= to_value
            {
                return Some(min_inclusive.ceil() as i32..max_exclusive.ceil() as i32);
            }
        }
        // Generalized monotone-input band. The input must not observe X or
        // Z at all (the band is used without a column), must be Y-monotone,
        // and its clamped-ramp values at the i32 extremes stay finite.
        if df.depends_on_axis(input, Axis::X) || df.depends_on_axis(input, Axis::Z) {
            return None;
        }
        let dir = sampler_y_dirs(df)[input as usize];
        if dir == SamplerYDir::None || dir == SamplerYDir::Const {
            return None;
        }
        let v_at = |y: i32| eval_plain(df, input, FunctionContext::new(0, y, 0));
        let (v_min, v_max) = (v_at(i32::MIN), v_at(i32::MAX));
        if !v_min.is_finite() || !v_max.is_finite() {
            return None;
        }
        let inc = match dir {
            SamplerYDir::Inc => true,
            SamplerYDir::Dec => false,
            SamplerYDir::Any => v_min <= v_max,
            _ => return None,
        };
        // First index in `[i32::MIN, i32::MAX + 1)` satisfying the (monotone)
        // predicate; the sentinel end is never evaluated.
        let lower_bound = |pred: &dyn Fn(f32) -> bool| -> i64 {
            let (mut lo, mut hi) = (i32::MIN as i64, i32::MAX as i64 + 1);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if pred(v_at(mid as i32)) {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            lo
        };
        let (a, b) = if inc {
            (
                lower_bound(&|v| v >= min_inclusive),
                lower_bound(&|v| v >= max_exclusive),
            )
        } else {
            (
                lower_bound(&|v| v < max_exclusive),
                lower_bound(&|v| v < min_inclusive),
            )
        };
        if a > b {
            return None;
        }
        // Verify both edges against exact point evaluations. Interior
        // values are in-band by the structural monotonicity proof; the
        // edge checks also reject any non-monotone surprise at the seams.
        let in_band = |v: f32| v >= min_inclusive && v < max_exclusive;
        let mut ok = true;
        if a > i32::MIN as i64 {
            ok &= !in_band(v_at((a - 1) as i32));
        }
        if a < b {
            ok &= in_band(v_at(a as i32)) && in_band(v_at((b - 1) as i32));
        }
        if b <= i32::MAX as i64 {
            ok &= !in_band(v_at(b as i32));
        }
        if !ok {
            return None;
        }
        if a == b {
            let x = a.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            return Some(x..x);
        }
        if b > i32::MAX as i64 {
            return None;
        }
        Some(a as i32..b as i32)
    }

    /// `DfRewriteRule.SliceUniformAxes` (`DfRewriteRule`)
    /// slices a Y-invariant sampler at Y=0. `SamplerContext.sampleValueCached`
    /// (`SamplerContext`)
    /// then reuses its last point for a whole column in Y-inner volume order.
    /// Slice the unused axis before evaluation, keeping point arithmetic.
    pub(crate) fn for_quart_columns(function: DensityFunction) -> Self {
        let mut sampler = Self::new(function);
        for i in 0..sampler.function.node_count() {
            let idx = i as u32;
            if (idx == sampler.function.root() || sampler.function.is_cache(idx))
                && y_invariant(&sampler.function, idx)
            {
                let cache = SampleCache::UniformY(None);
                if let Some(slot) = sampler.slots[i] {
                    sampler.caches[slot] = cache;
                } else {
                    sampler.slots[i] = Some(sampler.caches.len());
                    sampler.caches.push(cache);
                }
            }
        }
        sampler
    }

    /// Chunk-wide conservative vein check: returns `Some(false)` when guaranteed zero
    /// veins anywhere in the current 16×16 chunk (after a single SIMD `noise_column` scan
    /// of the 5×5×8 toggle corner grid), `Some(true)` if at least one cell can have a vein,
    /// or `None` when not supported.
    #[inline]
    pub(crate) fn chunk_has_any_vein(&mut self) -> Option<bool> {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            return chunk_has_any_vein_aot(&mut aot.sampler, aot.noises.as_ref());
        }
        None
    }

    /// Fused Overworld copper + iron chunk-wide vein scan sharing one 16-level
    /// `ore_veininess` column evaluation per XZ corner (plus border-column sharing).
    #[inline]
    #[allow(unused_variables)]
    pub(crate) fn chunk_has_copper_and_iron_veins(
        copper: &mut Self,
        iron: &mut Self,
    ) -> Option<(bool, bool)> {
        #[cfg(feature = "vanilla-aot")]
        if let (Some(c_aot), Some(i_aot)) = (&mut copper.aot_ore_vein, &mut iron.aot_ore_vein) {
            return chunk_has_copper_iron_aot(
                &mut c_aot.sampler,
                &mut i_aot.sampler,
                c_aot.noises.as_ref(),
            );
        }
        None
    }

    /// Fast 8-block Y-cell vein presence check (`y0 = y & !7`) for `OverworldUndergroundFast` (`EG6`).
    /// Returns `Some(false)` iff guaranteed negative for all `y in y0..y0+8` at `(x, z)`.
    #[inline]
    pub(crate) fn cell_can_have_vein(&mut self, x: i32, y0: i32, z: i32) -> Option<bool> {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            return cell_can_have_vein_aot(&mut aot.sampler, aot.noises.as_ref(), x, y0, z);
        }
        let fast = self.runtime_ore_vein.as_mut()?;
        Some(fast.cell_can_have_vein(&self.function, x, y0, z))
    }

    /// `OreVeinRule.compile`'s density getters
    /// (`OreVeinRule`).
    /// A sampler's cache is never shared across worlds or seeds.
    pub(crate) fn sample(&mut self, ctx: FunctionContext) -> f32 {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            return sample_ore_vein_aot(&mut aot.sampler, aot.noises.as_ref(), ctx.x, ctx.y, ctx.z);
        }
        if let Some(fast) = &mut self.runtime_ore_vein {
            return fast.sample(&self.function, ctx.x, ctx.y, ctx.z);
        }
        sample_node(&self.function, &self.slots, &mut self.caches, self.function.root(), ctx)
    }

    pub(crate) fn reset(&mut self, origin: Position, height: i32) {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            aot.sampler.reset(origin, height);
            return;
        }
        if let Some(fast) = &mut self.runtime_ore_vein {
            fast.reset(origin, height);
            return;
        }
        for cache in &mut self.caches {
            match cache {
                SampleCache::Point(last) | SampleCache::UniformY(last) => *last = None,
                SampleCache::Corners(values) => values.clear(),
                SampleCache::Grid(grid) => grid.reset(origin, height),
                SampleCache::Lerps(last) => *last = None,
            }
        }
    }
}

// Conservative point-sampler dependency analysis. In particular, interpolation
// O(1) lookup against the table precomputed once in `Compiler::finish`.
#[inline]
pub(crate) fn y_invariant(function: &DensityFunction, idx: u32) -> bool {
    function.is_y_invariant_node(idx)
}


/// Uncached point evaluation of one subtree (exact `eval_node` semantics),
/// used for band edge probes where no sampler state may be consulted.
fn eval_plain(function: &DensityFunction, idx: u32, ctx: FunctionContext) -> f32 {
    function.eval_node(idx, ctx, &mut |child, point| eval_plain(function, child, point))
}

/// `SamplerContext.sampleValueCached`
/// (`SamplerContext`).
fn sample_node(function: &DensityFunction, slots: &[Option<usize>], caches: &mut [SampleCache], idx: u32, ctx: FunctionContext) -> f32 {
    let ctx = match slots[idx as usize].map(|slot| &caches[slot]) {
        Some(SampleCache::UniformY(_)) => FunctionContext::new(ctx.x, 0, ctx.z),
        _ => ctx,
    };
    let pos = (ctx.x, ctx.y, ctx.z);
    if let Some(slot) = slots[idx as usize] {
        let cached = match &caches[slot] {
            SampleCache::Point(Some((key, value))) if *key == pos && !value.is_nan() => Some(*value),
            SampleCache::Corners(values) => values.get(&pos).copied(),
            SampleCache::Grid(grid) => grid.get(pos),
            SampleCache::Lerps(last) => {
                let last = *last;
                return sample_interpolated(function, slots, caches, idx, ctx, slot, last);
            }
            SampleCache::UniformY(Some((key, value)))
                if *key == (ctx.x, 0, ctx.z) && !value.is_nan() => Some(*value),
            _ => None,
        };
        if let Some(value) = cached {
            return value;
        }
    }
    let value = function.eval_node(idx, ctx, &mut |child, point| sample_node(function, slots, caches, child, point));
    if let Some(slot) = slots[idx as usize] {
        match &mut caches[slot] {
            SampleCache::Point(last) => *last = Some((pos, value)),
            SampleCache::Corners(values) => { values.insert(pos, value); }
            SampleCache::UniformY(last) => *last = Some(((ctx.x, 0, ctx.z), value)),
            SampleCache::Grid(grid) => grid.insert(pos, value),
            SampleCache::Lerps(_) => unreachable!("the interpolator was handled above"),
        }
    }
    value
}

fn sample_interpolated(
    function: &DensityFunction,
    slots: &[Option<usize>],
    caches: &mut [SampleCache],
    idx: u32,
    ctx: FunctionContext,
    slot: usize,
    last: Option<LerpMemo>,
) -> f32 {
    use crate::mth::lerp_f32;

    let (xz, y, input) = function.interpolated(idx).expect("compiled interpolator");
    // for_surface builds this cache only for positive powers of two.
    let (rx, ry, rz) = (ctx.x & (xz - 1), ctx.y & (y - 1), ctx.z & (xz - 1));
    // The point evaluator returns an exact corner without any lerps there.
    if rx == 0 && ry == 0 && rz == 0 {
        return sample_node(function, slots, caches, input, ctx);
    }
    let (x0, y0, z0) = (ctx.x - rx, ctx.y - ry, ctx.z - rz);
    let key = (ctx.x, y0, z0);
    let [v00, v10, v01, v11] = match last {
        Some((old, values, _, _)) if old == key => values,
        _ => {
            let mut corner = |dx: i32, dy: i32, dz: i32| {
                sample_node(function, slots, caches, input, FunctionContext::new(
                    x0 + dx * xz, y0 + dy * y, z0 + dz * xz,
                ))
            };
            let ax = rx as f32 / xz as f32;
            // Preserve Mth.lerp3's X-pair order, then lerp Y and Z below.
            let values = [
                lerp_f32(ax, corner(0, 0, 0), corner(1, 0, 0)),
                lerp_f32(ax, corner(0, 1, 0), corner(1, 1, 0)),
                lerp_f32(ax, corner(0, 0, 1), corner(1, 0, 1)),
                lerp_f32(ax, corner(0, 1, 1), corner(1, 1, 1)),
            ];
            let lo = values[0].min(values[1]).min(values[2].min(values[3]));
            let hi = values[0].max(values[1]).max(values[2].max(values[3]));
            caches[slot] = SampleCache::Lerps(Some((key, values, lo, hi)));
            values
        }
    };
    let ay = ry as f32 / y as f32;
    let az = rz as f32 / xz as f32;
    lerp_f32(az, lerp_f32(ay, v00, v10), lerp_f32(ay, v01, v11))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RandomState, sample_points};

    #[test]
    fn interpolation_corners_are_reused_without_changing_point_bits() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        let function = rs.named_density("minecraft:overworld/ore_vein/toggle").unwrap();
        let mut sampler = PointDensitySampler::new(function.clone());
        for x in -4..0 {
            for z in -4..0 {
                for y in (-8..0).rev() {
                    let point = FunctionContext::new(x, y, z);
                    assert_eq!(sampler.sample(point).to_bits(), function.compute(point).to_bits());
                }
            }
        }
        let corners: usize = sampler.caches.iter().map(|cache| match cache {
            SampleCache::Corners(values) => values.len(),
            _ => 0,
        }).sum();
        assert_eq!(corners, 8, "128 blocks must sample only the cell's eight distinct corners");
    }

    #[test]
    fn surface_corners_and_x_lerps_keep_point_bits_across_chunks() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        #[allow(unused_mut)]
        let mut df = rs.named_density("minecraft:overworld/ore_vein/toggle").unwrap();
        #[cfg(feature = "vanilla-aot")]
        {
            df = df.with_aot_ore_vein(None);
        }
        let mut sampler = PointDensitySampler::for_surface(df.clone());
        let mut allocation = None;
        for (cx, cz) in [(-16, -16), (0, 16), (-16, -16)] {
            sampler.reset((cx, -64, cz), 384);
            for x in cx..cx + 4 {
                for z in cz..cz + 4 {
                    for y in (-8..0).rev() {
                        let p = FunctionContext::new(x, y, z);
                        assert_eq!(sampler.sample(p).to_bits(), df.compute(p).to_bits(), "{p:?}");
                    }
                }
            }
            let grid = sampler.caches.iter().find_map(|cache| match cache {
                SampleCache::Grid(grid) => Some(grid),
                _ => None,
            }).unwrap();
            assert_eq!(grid.values.len(), 1225);
            assert_eq!(grid.values.iter().filter(|x| !x.is_nan()).count(), 8);
            assert!(grid.overflow.is_empty());
            assert_eq!(*allocation.get_or_insert(grid.values.as_ptr()), grid.values.as_ptr());
            assert!(sampler.caches.iter().any(|c| matches!(c, SampleCache::Lerps(Some(_)))));
            let outside = FunctionContext::new(cx - 7, -17, cz - 1);
            assert_eq!(sampler.sample(outside).to_bits(), df.compute(outside).to_bits());
        }
    }

    #[test]
    fn ore_y_gates_only_reject_nonpositive_point_samples() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        for (field, band) in [("copper_density", 0..50), ("iron_density", -60..-8)] {
            let df = rs.named_density(&format!("minecraft:overworld/ore_vein/{field}")).unwrap();
            let sampler = PointDensitySampler::for_surface(df.clone());
            assert!(
                RuntimeOreVeinFast::try_match(&df).is_some(),
                "RuntimeOreVeinFast must match vanilla 26.4 {field}"
            );
            assert_eq!(sampler.positive_y_band().as_ref(), Some(&band));
            for y in (-64..64).chain([-4065, 4063]).filter(|y| !band.contains(y)) {
                assert!(df.compute(FunctionContext::new(17, y, 19)) <= 0.0);
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn aot_ore_vein_cell_can_have_vein_matches_runtime_fast_and_never_prunes_positive() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        for field in ["copper_density", "iron_density"] {
            let df = rs.named_density(&format!("minecraft:overworld/ore_vein/{field}")).unwrap();
            let mut aot_sampler = PointDensitySampler::for_surface(df.clone());
            assert!(aot_sampler.aot_ore_vein.is_some(), "expected AOT sampler for {field}");
            let mut rt_sampler = PointDensitySampler::for_surface(df.clone().with_aot_ore_vein(None));
            assert!(rt_sampler.runtime_ore_vein.is_some(), "expected RuntimeOreVeinFast for {field}");

            aot_sampler.reset((0, -64, 0), 384);
            rt_sampler.reset((0, -64, 0), 384);
            let mut pruned = 0usize;
            for x in 0..16 {
                for z in 0..16 {
                    for y0 in (-64..64).step_by(8) {
                        let aot_ans = aot_sampler.cell_can_have_vein(x, y0, z);
                        let rt_ans = rt_sampler.cell_can_have_vein(x, y0, z);
                        assert_eq!(aot_ans, rt_ans, "{field} cell_can_have_vein mismatch at ({x},{y0},{z})");
                        if aot_ans == Some(false) {
                            pruned += 1;
                            for dy in 0..8 {
                                let v = aot_sampler.sample(FunctionContext::new(x, y0 + dy, z));
                                assert!(v <= 0.0, "{field} pruned positive sample {v} at ({x},{},{z})", y0 + dy);
                            }
                        }
                    }
                }
            }
            assert!(pruned > 0, "{field}: expected AOT cell_can_have_vein to prune empty cells");
        }
    }

    #[test]
    fn material_density_samplers_match_vanilla_263_fixtures() {
        // Probe density-all on the pinned 26.3 jar: six ore fields, 250 points,
        // four seeds, the same oracle fixtures tests/density.rs compares.
        let fields = [
            ("vein_toggle", "toggle"), ("vein_gap", "gap"),
            ("vein_richness", "richness"), ("vein_mask", "mask"),
            ("vein_copper_density", "copper_density"), ("vein_iron_density", "iron_density"),
        ];
        let mut compared = 0;
        for seed in [20260930, 0, -1, 123456789] {
            let rs = RandomState::create("minecraft:overworld", seed);
            let path = format!("{}/tests/fixtures/density-{seed}.json", env!("CARGO_MANIFEST_DIR"));
            let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            for (field, name) in fields {
                let function = rs.named_density(&format!("minecraft:overworld/ore_vein/{name}")).unwrap();
                let mut sampler = PointDensitySampler::new(function);
                let mut surface = PointDensitySampler::for_surface(sampler.function.clone());
                for (i, (x, y, z)) in sample_points(250).into_iter().enumerate() {
                    let expected = u32::from_str_radix(fixture["minecraft:overworld"][field][i].as_str().unwrap(), 16).unwrap();
                    let actual = sampler.sample(FunctionContext::new(x as i32, y as i32, z as i32));
                    assert_eq!(actual.to_bits(), expected, "{field} @{seed} point {i}");
                    let point = FunctionContext::new(x as i32, y as i32, z as i32);
                    surface.reset((point.x & !15, -64, point.z & !15), 384);
                    assert_eq!(surface.sample(point).to_bits(), expected, "{field} optimized @{seed} point {i}");
                    compared += 1;
                }
            }
        }
        assert_eq!(compared, 6000);
        eprintln!("material density vanilla 26.3: {compared}/6000 point bits match");
    }

    #[test]
    fn quart_column_climate_matches_vanilla_263_fixtures() {
        let mut compared = 0;
        for seed in [20260930, 0, -1, 123456789] {
            let path = format!("{}/tests/fixtures/density-{seed}.json", env!("CARGO_MANIFEST_DIR"));
            let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            for preset in ["minecraft:overworld", "minecraft:nether", "minecraft:end"] {
                let rs = RandomState::create(preset, seed);
                for field in ["temperature", "vegetation", "continents", "erosion", "depth", "ridges"] {
                    let function = rs.router_field(field);
                    let mut sampler = PointDensitySampler::for_quart_columns(function.clone());
                    for (i, (x, y, z)) in sample_points(250).into_iter().enumerate() {
                        let expected = u32::from_str_radix(fixture[preset][field][i].as_str().unwrap(), 16).unwrap();
                        let actual = sampler.sample(FunctionContext::new(x as i32, y as i32, z as i32));
                        assert_eq!(actual.to_bits(), expected, "{preset}.{field} @{seed} point {i}");
                        compared += 1;
                    }
                }
            }
        }
        assert_eq!(compared, 18000);
        eprintln!("quart-column climate vanilla 26.3: {compared}/18000 point bits match");
    }

    #[test]
    fn quart_column_climate_reuses_xz_without_reordering_biomes() {
        use crate::{BiomeSource, Sampler};
        for preset in ["minecraft:overworld", "minecraft:nether"] {
            let rs = RandomState::create(preset, 332303982);
            let sampler = Sampler::from_router(rs.router());
            let source = BiomeSource::from_preset(preset);
            // Independent RTrees keep last-result warm starts separate, while
            // section -> x -> y -> z order remains LevelChunkSection.
            let reference_source = BiomeSource::from_preset(preset);
            for cx in [-2, 0, 17] {
                let cached = crate::chunk::fill_palette_from_noise(&source, &sampler, cx, -1, -64, 384, None);
                for section in 0..24 {
                    for x in 0..4 {
                        for y in 0..4 {
                            for z in 0..4 {
                                let qx = cx * 4 + x as i32;
                                let qy = -16 + section as i32 * 4 + y as i32;
                                let qz = -4 + z as i32;
                                let expected = reference_source.get_noise_biome(qx, qy, qz, &sampler);
                                assert_eq!(cached[section][(y * 4 + z) * 4 + x], expected);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn neighbouring_chunk_interleave_preserves_fresh_climate_point_bits() {
        // Each biome resolver owns its buffers (MultiNoiseBiomeSource);
        // NoiseChunk likewise creates a context-local sampler set.
        // Keep A alive while sampling B, then revisit A. Also deliberately reuse
        // one point sampler across both chunks to exercise the full coordinate
        // tags (the old sixteen-slot layout collides at these chunk boundaries).
        for seed in [20260930, 332303982] {
            for preset in ["minecraft:overworld", "minecraft:nether"] {
                let rs = RandomState::create(preset, seed);
                for field in ["temperature", "vegetation", "continents", "erosion", "depth", "ridges"] {
                    let function = rs.router_field(field);
                    let mut a = PointDensitySampler::for_quart_columns(function.clone());
                    let mut b = PointDensitySampler::for_quart_columns(function.clone());
                    let mut shared = PointDensitySampler::for_quart_columns(function.clone());
                    for x in [0, 12] {
                        for z in [0, 12] {
                            for y in [-64, -4, 0, 64, 128, 316] {
                                let point_a = FunctionContext::new(-16 + x, y, z);
                                let point_b = FunctionContext::new(x, y, z);
                                for (in_a, point) in [(true, point_a), (false, point_b), (true, point_a)] {
                                    let sampler = if in_a { &mut a } else { &mut b };
                                    let expected = function.compute(point).to_bits();
                                    assert_eq!(sampler.sample(point).to_bits(), expected,
                                        "{preset}.{field} @{seed} local {point:?}");
                                    assert_eq!(shared.sample(point).to_bits(), expected,
                                        "{preset}.{field} @{seed} shared {point:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn quart_column_cache_normalizes_only_uniform_y_dependencies() {
        let rs = RandomState::create("minecraft:overworld", 0);
        let noises = FxHashMap::default();
        let empty = FxHashMap::default();
        let gradient = serde_json::json!({
            "type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": 1.5, "to_value": -1.5
        });
        for document in [
            serde_json::json!({"type":"minecraft:cache", "input":gradient}),
            serde_json::json!({"type":"minecraft:slice", "axis":"y", "coordinate":17, "input":gradient}),
            serde_json::json!({
                "type":"minecraft:cache", "input":{
                    "type":"minecraft:gradient", "axis":"x",
                    "from_coordinate":-64, "to_coordinate":320,
                    "from_value":1.5, "to_value":-1.5
                }
            }),
        ] {
            let mut compiler = crate::density::Compiler::new(&empty, &noises, 0, false, rs.positional);
            let root = compiler.compile_value(&document);
            let function = compiler.finish(root);
            let mut sampler = PointDensitySampler::for_quart_columns(function.clone());
            for x in [-32, 0, 16, 1, -31, 0] {
                for y in [-64, 0, 128, 319] {
                    let ctx = FunctionContext::new(x, y, -4);
                    assert_eq!(sampler.sample(ctx).to_bits(), function.compute(ctx).to_bits());
                }
            }
        }
    }

    #[test]
    fn uniform_y_expensive_subtrees_reuse_column_values_bit_exact() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let mut params = FxHashMap::default();
        params.insert(
            "minecraft:test".to_string(),
            crate::synth263::NormalNoise::parity_parameters(-3, &[1.0, 0.5]),
        );
        let named = FxHashMap::default();
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let doc = serde_json::json!({"type": "minecraft:add",
            "left": {"type": "minecraft:noise", "noise": "minecraft:test",
                "xz_scale": 0.25, "y_scale": 0.0},
            "right": {"type": "minecraft:mul", "left": grad_x, "right": 3.0}});
        let mut compiler = crate::density::Compiler::new(&named, &params, 7, false, rs.positional);
        let root = compiler.compile_value(&doc);
        let function = compiler.finish(root);
        let mut sampler = PointDensitySampler::new(function.clone());
        assert!(
            sampler.caches.iter().any(|c| matches!(c, SampleCache::UniformY(_))),
            "expected a selective UniformY slot for the Y-invariant noise subtree"
        );
        for (x, z) in [(8, -12), (-20, 4)] {
            for y in (-64..320).step_by(7) {
                let ctx = FunctionContext::new(x, y, z);
                assert_eq!(sampler.sample(ctx).to_bits(), function.compute(ctx).to_bits());
            }
            for y in (-64..320).step_by(11).rev() {
                let ctx = FunctionContext::new(x, y, z);
                assert_eq!(sampler.sample(ctx).to_bits(), function.compute(ctx).to_bits());
            }
        }
        // Real spline-over-2D-noise field down whole columns.
        let erosion = rs.router_field("erosion").clone();
        let mut sampler = PointDensitySampler::new(erosion.clone());
        for (x, z) in [(8, -12), (-20, 4), (0, 0)] {
            for y in (-64..320).step_by(16) {
                let ctx = FunctionContext::new(x, y, z);
                assert_eq!(sampler.sample(ctx).to_bits(), erosion.compute(ctx).to_bits());
            }
        }
    }

    #[test]
    fn positive_y_band_generalizes_monotone_inputs() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let rc = |input: serde_json::Value, min: f64, max: f64| {
            serde_json::json!({"type": "minecraft:range_choice", "input": input,
                "min_inclusive": min, "max_exclusive": max,
                "when_in_range": 1.0, "when_out_of_range": -1.0})
        };
        let scaled = serde_json::json!({"type": "minecraft:mul", "left": grad_y.clone(), "right": 2.0});
        let shifted = serde_json::json!({"type": "minecraft:add", "left": grad_y.clone(), "right": 100.0});
        let decreasing = serde_json::json!({"type": "minecraft:sub", "left": 100.0, "right": grad_y.clone()});
        let cases: Vec<(serde_json::Value, Option<std::ops::Range<i32>>)> = vec![
            (rc(grad_y.clone(), -10.0, 40.0), Some(-10..40)),
            (rc(scaled.clone(), -10.0, 40.0), Some(-5..20)),
            (rc(shifted, 0.0, 50.0), Some(i32::MIN..-50)),
            (rc(decreasing, 0.0, 50.0), Some(51..101)),
            (
                serde_json::json!({"type": "minecraft:cache", "input": rc(scaled, -10.0, 40.0)}),
                Some(-5..20),
            ),
            (
                rc(serde_json::json!({"type": "minecraft:abs", "input": grad_y.clone()}), -10.0, 40.0),
                None,
            ),
            (
                rc(serde_json::json!({"type": "minecraft:add", "left": grad_y.clone(), "right": grad_x}), -10.0, 40.0),
                None,
            ),
        ];
        for (doc, expected) in cases {
            let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(&doc);
            let function = compiler.finish(root);
            let sampler = PointDensitySampler::new(function.clone());
            let band = sampler.positive_y_band();
            assert_eq!(band, expected, "band for {doc}");
            if let Some(band) = &band {
                for y in -80..340 {
                    let in_band = band.contains(&y);
                    let positive = function.compute(FunctionContext::new(3, y, -7)) > 0.0;
                    assert_eq!(in_band, positive, "y={y} band={band:?} doc={doc}");
                }
            }
        }
    }

    #[test]
    fn positive_y_band_rejects_nonmonotone_mul_div_and_zero_inputs() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_x = serde_json::json!({"type": "minecraft:gradient", "axis": "x",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        // Y-constant, X/Z-independent (the slice fixes x=0) but not a
        // compile-time constant, so parents stay `Binary`: value 4/3.
        let slice_x = serde_json::json!({"type": "minecraft:slice", "axis": "x",
            "coordinate": 0, "input": grad_x});
        let const_dir = serde_json::json!({"type": "minecraft:add",
            "left": slice_x.clone(), "right": 2.0});
        let neg_const_dir = serde_json::json!({"type": "minecraft:add",
            "left": slice_x, "right": -2.0});
        let abs_y = serde_json::json!({"type": "minecraft:abs", "input": grad_y.clone()});
        let rc = |input: serde_json::Value, min: f64, max: f64| {
            serde_json::json!({"type": "minecraft:range_choice", "input": input,
                "min_inclusive": min, "max_exclusive": max,
                "when_in_range": 1.0, "when_out_of_range": -1.0})
        };
        let mul = |l: serde_json::Value, r: serde_json::Value| {
            serde_json::json!({"type": "minecraft:mul", "left": l, "right": r})
        };
        let div = |l: serde_json::Value, r: serde_json::Value| {
            serde_json::json!({"type": "minecraft:div", "left": l, "right": r})
        };
        let cases: Vec<(serde_json::Value, Option<std::ops::Range<i32>>)> = vec![
            // Mul(Const, None) and Div(None, Const): the old `Any` claim
            // located a single band by binary search over a V-shaped
            // interior. The true positive set here happens to be one
            // interval around y=0, but the band must be declined, not
            // guessed from endpoints.
            (rc(mul(const_dir.clone(), abs_y.clone()), -10.0, 41.0), None),
            (rc(div(abs_y.clone(), const_dir.clone()), -10.0, 41.0), None),
            // Zero times a non-monotone operand (`0 * inf` interiors).
            (rc(mul(abs_y.clone(), serde_json::json!(0.0)), -10.0, 41.0), None),
            // Monotone operands through Binary Mul/Div keep working and
            // agree with scalar evaluation at every Y.
            (rc(mul(const_dir.clone(), grad_y.clone()), -10.0, 41.0), Some(-7..31)),
            (rc(div(grad_y.clone(), const_dir.clone()), -10.0, 41.0), Some(-13..55)),
            (rc(mul(neg_const_dir, grad_y.clone()), -10.0, 41.0), Some(-15..4)),
        ];
        for (doc, expected) in cases {
            let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(&doc);
            let function = compiler.finish(root);
            let sampler = PointDensitySampler::new(function.clone());
            let band = sampler.positive_y_band();
            assert_eq!(band, expected, "band for {doc}");
            if let Some(band) = &band {
                for y in -80..340 {
                    let in_band = band.contains(&y);
                    let positive = function.compute(FunctionContext::new(3, y, -7)) > 0.0;
                    assert_eq!(in_band, positive, "y={y} band={band:?} doc={doc}");
                }
            } else {
                // Ground truth for the declined bands: positive on both
                // sides of y=0 near the apex and negative far out (a
                // monotone binary search cannot represent this shape);
                // the zero-product case is instead positive everywhere
                // because every finite product is exactly 0.
                let at = |y: i32| function.compute(FunctionContext::new(0, y, 0)) > 0.0;
                if at(200) {
                    assert!(at(0) && at(-200) && at(200), "zero-product shape for {doc}");
                } else {
                    assert!(at(0) && at(-20) && at(20) && !at(-200) && !at(200), "scalar shape for {doc}");
                }
            }
        }
    }

    #[test]
    fn positive_y_band_rejects_minmax_masked_nonfinite_inputs() {
        let rs = RandomState::create("minecraft:overworld", 42);
        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let grad_y = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -64.0, "to_value": 320.0});
        let grad_big = serde_json::json!({"type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": -1.0e37, "to_value": 1.0e37});
        let mul = |l: serde_json::Value, r: serde_json::Value| {
            serde_json::json!({"type": "minecraft:mul", "left": l, "right": r})
        };
        let rc = |input: serde_json::Value, min: f64, max: f64| {
            serde_json::json!({"type": "minecraft:range_choice", "input": input,
                "min_inclusive": min, "max_exclusive": max,
                "when_in_range": 1.0, "when_out_of_range": -1.0})
        };
        let overflow = mul(grad_big.clone(), serde_json::json!(100.0));
        let zero_overflow = mul(overflow.clone(), serde_json::json!(0.0));
        let min_masked = serde_json::json!({"type": "minecraft:min",
            "left": zero_overflow.clone(), "right": 10.0});
        let dip = serde_json::json!({"type": "minecraft:add",
            "left": min_masked.clone(), "right": grad_y.clone()});
        let cases: Vec<(serde_json::Value, Option<std::ops::Range<i32>>)> = vec![
            // `min(0 * overflow, 10)` / `max(0 * overflow, -10)` are
            // `10, 0, 10` / `-10, 0, -10` over Y: `Min`/`Max` mask the
            // NaN ends, so finite i32-extreme probes must not license a
            // band (or a monotone binary search) over the interior.
            (rc(min_masked.clone(), 0.0, 10.0), None),
            (
                rc(
                    serde_json::json!({"type": "minecraft:max",
                        "left": zero_overflow.clone(), "right": -10.0}),
                    -1.0,
                    5.0,
                ),
                None,
            ),
            // Adding the ramp to the masked constant was claimed `Inc`:
            // the input dips from 70 at y=60 back to 65 at y=65 when the
            // masked operand switches, so the true in-band set for
            // `[0, 66)` is two intervals, not one band.
            (rc(dip.clone(), 0.0, 66.0), None),
            // Finite `Min`/`Max` counterparts keep their exact bands.
            (
                rc(
                    serde_json::json!({"type": "minecraft:min",
                        "left": mul(grad_y.clone(), serde_json::json!(2.0)),
                        "right": 30.0}),
                    -10.0,
                    25.0,
                ),
                Some(-5..13),
            ),
            (
                rc(
                    serde_json::json!({"type": "minecraft:max",
                        "left": mul(grad_y.clone(), serde_json::json!(2.0)),
                        "right": -30.0}),
                    -10.0,
                    25.0,
                ),
                Some(-5..13),
            ),
        ];
        for (doc, expected) in cases {
            let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(&doc);
            let function = compiler.finish(root);
            let sampler = PointDensitySampler::new(function.clone());
            let band = sampler.positive_y_band();
            assert_eq!(band, expected, "band for {doc}");
            if let Some(band) = &band {
                for y in -80..340 {
                    let in_band = band.contains(&y);
                    let positive = function.compute(FunctionContext::new(3, y, -7)) > 0.0;
                    assert_eq!(in_band, positive, "y={y} band={band:?} doc={doc}");
                }
            }
        }
        // Scalar ground truth for the declined dip band: in range at
        // y=0 and again at y=65, out of range between (y=60) and beyond.
        let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
        let root = compiler.compile_value(&rc(dip, 0.0, 66.0));
        let function = compiler.finish(root);
        let positive = |y: i32| function.compute(FunctionContext::new(0, y, 0)) > 0.0;
        assert!(positive(0) && !positive(60) && positive(65) && !positive(200), "dip shape");
        // A `Lerp` with an unbounded alpha taints its subtree even under
        // a Y slice (which otherwise manufactures constness); a bounded
        // alpha keeps it.
        let slice_lerp = |alpha: serde_json::Value| {
            serde_json::json!({"type": "minecraft:slice", "axis": "y",
                "coordinate": 3,
                "input": {"type": "minecraft:lerp", "alpha": alpha,
                    "first": grad_y.clone(), "second": grad_y.clone()}})
        };
        for (alpha, expected) in [
            (overflow, SamplerYDir::None),
            (grad_y.clone(), SamplerYDir::Const),
        ] {
            let mut compiler =
                crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
            let root = compiler.compile_value(&slice_lerp(alpha));
            let function = compiler.finish(root);
            assert_eq!(
                sampler_y_dirs(&function)[function.root() as usize],
                expected,
                "slice_y lerp root dir"
            );
        }
    }
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn sample_ore_vein_aot_avx512(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(noises);
    sampler.sample(&wrapped, x, y, z)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn sample_ore_vein_aot_avx2(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(noises);
    sampler.sample(&wrapped, x, y, z)
}

#[cfg(feature = "vanilla-aot")]
#[inline(always)]
fn sample_ore_vein_aot(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { sample_ore_vein_aot_avx512(sampler, noises, x, y, z) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { sample_ore_vein_aot_avx2(sampler, noises, x, y, z) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { sample_ore_vein_aot_avx2(sampler, noises, x, y, z) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(noises);
        return sampler.sample(&wrapped, x, y, z);
    }
    #[allow(unreachable_code)]
    sampler.sample(noises, x, y, z)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn cell_can_have_vein_aot_avx512(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y0: i32,
    z: i32,
) -> Option<bool> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(noises);
    sampler.cell_can_have_vein(&wrapped, x, y0, z)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn cell_can_have_vein_aot_avx2(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y0: i32,
    z: i32,
) -> Option<bool> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(noises);
    sampler.cell_can_have_vein(&wrapped, x, y0, z)
}

#[cfg(feature = "vanilla-aot")]
#[inline(always)]
fn cell_can_have_vein_aot(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y0: i32,
    z: i32,
) -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { cell_can_have_vein_aot_avx512(sampler, noises, x, y0, z) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { cell_can_have_vein_aot_avx2(sampler, noises, x, y0, z) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { cell_can_have_vein_aot_avx2(sampler, noises, x, y0, z) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(noises);
        return sampler.cell_can_have_vein(&wrapped, x, y0, z);
    }
    #[allow(unreachable_code)]
    sampler.cell_can_have_vein(noises, x, y0, z)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn chunk_has_any_vein_aot_avx512(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<bool> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(noises);
    sampler.chunk_has_any_vein(&wrapped)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn chunk_has_any_vein_aot_avx2(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<bool> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(noises);
    sampler.chunk_has_any_vein(&wrapped)
}

#[cfg(feature = "vanilla-aot")]
#[inline(always)]
fn chunk_has_any_vein_aot(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { chunk_has_any_vein_aot_avx512(sampler, noises) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { chunk_has_any_vein_aot_avx2(sampler, noises) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { chunk_has_any_vein_aot_avx2(sampler, noises) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(noises);
        return sampler.chunk_has_any_vein(&wrapped);
    }
    #[allow(unreachable_code)]
    sampler.chunk_has_any_vein(noises)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn chunk_has_copper_iron_aot_avx512(
    copper: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    iron: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<(bool, bool)> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(noises);
    worldgen_vanilla_aot::OreVeinAotSampler::scan_chunk_copper_iron_toggles(&wrapped, copper, iron)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn chunk_has_copper_iron_aot_avx2(
    copper: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    iron: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<(bool, bool)> {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(noises);
    worldgen_vanilla_aot::OreVeinAotSampler::scan_chunk_copper_iron_toggles(&wrapped, copper, iron)
}

#[cfg(feature = "vanilla-aot")]
#[inline(always)]
fn chunk_has_copper_iron_aot(
    copper: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    iron: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
) -> Option<(bool, bool)> {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { chunk_has_copper_iron_aot_avx512(copper, iron, noises) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { chunk_has_copper_iron_aot_avx2(copper, iron, noises) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { chunk_has_copper_iron_aot_avx2(copper, iron, noises) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(noises);
        return worldgen_vanilla_aot::OreVeinAotSampler::scan_chunk_copper_iron_toggles(
            &wrapped, copper, iron,
        );
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::OreVeinAotSampler::scan_chunk_copper_iron_toggles(noises, copper, iron)
}
