//! Ahead-of-time transpiled vanilla 26.3 Overworld and Nether density evaluators.
//!
//! Leaf crate with zero runtime dependencies. Compiled once from the embedded
//! vanilla Overworld JSON assets and cached by Cargo across all edits to
//! `crates/worldgen`, `crates/world`, and `crates/server`.

use std::collections::HashMap;

/// Cached Overworld `FinalInterp0` border column (`y = -64..=320`, step 8, 49 levels)
/// shared across adjacent chunks at `gx ∈ {0, 4}` or `gz ∈ {0, 4}` (36% of chunk columns).
#[derive(Clone, Copy, Debug)]
pub struct CachedBorderCol {
    pub out0: [f32; 49],
    /// Bit `yi` is 1 iff `out0[yi]` holds bit-exact `FinalInterp0::eval_root(y)`.
    pub exact_mask: u64,
    /// Bit `yi` is 1 iff `sloped_cheese(y) > 0.0` (exact for all 49 Y levels).
    pub sc_pos_mask: u64,
}

/// Runtime noise oracle supplied by `mc-worldgen`'s `RandomState`.
pub trait OverworldNoises {
    /// Column-hoisted state for a single 3D `NoiseStack` at fixed `(x, z)`.
    type Col;
    /// Column-hoisted state for `old_blended_noise` at fixed `(x, z)`.
    type BlendedCol;

    /// Point sample `NoiseStack::get(x, y, z)`.
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32;

    /// Prepare column-hoisted Perlin state for `NoiseStack` `id` at scaled `(x, z)`.
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col;

    /// Sample `NoiseStack` `id` at scaled `y` using column-hoisted state.
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32;

    /// Batch sample `NoiseStack` `id` at scaled `(x, z)` for `y = (y_start + i * y_step) * y_scale`.
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    );

    /// Batch sample `NoiseStack` `id` at scaled `(x, z)` for arbitrary `ys: &[i32]` scaled by `y_scale`.
    fn noise_column_ys(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_scale: f64,
        ys: &[i32],
        out: &mut [f32],
    );

    /// Batch sample `NoiseStack` `id` at `y = 0.0` across parallel `(xs[i], zs[i])`.
    fn noise_xz_batch(&self, id: usize, xs: &[f64], zs: &[f64], out: &mut [f32]);

    /// Prepare column-hoisted state for `overworld/base_3d_noise` (`old_blended_noise`).
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol;

    /// Sample `old_blended_noise` at block `y` using column-hoisted state.
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32;

    /// Batch sample `overworld/base_3d_noise` (`old_blended_noise`) at `(x, z)` for `ys: &[i32]`.
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]);

    /// Look up a cached border column `(bx, bz)` for standard Overworld (`y = -64..=320, step 8`).
    #[inline(always)]
    fn get_border_col(&self, _bx: i32, _bz: i32) -> Option<CachedBorderCol> {
        None
    }

    /// Publish or merge a computed border column `(bx, bz)` into the shared cache.
    #[inline(always)]
    fn put_border_col(&self, _bx: i32, _bz: i32, _col: &CachedBorderCol) {}

    /// Look up cached 16-level `ore_veininess` toggle border column (`y = -64..=56`, step 8).
    #[inline(always)]
    fn get_vein_border_col(&self, _bx: i32, _bz: i32) -> Option<[f32; 16]> {
        None
    }

    /// Publish 16-level `ore_veininess` toggle border column (`y = -64..=56`, step 8).
    #[inline(always)]
    fn put_vein_border_col(&self, _bx: i32, _bz: i32, _col: &[f32; 16]) {}
}

#[inline(always)]
fn clamp_f32(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[inline(always)]
fn lerp_f32(alpha: f32, p0: f32, p1: f32) -> f32 {
    p0 + alpha * (p1 - p0)
}

#[inline(always)]
fn floor_f32(v: f32) -> i32 {
    let i = v as i32;
    if i != i32::MIN && (i as f32) > v {
        i - 1
    } else {
        i
    }
}

#[inline(always)]
fn squeeze_f32(input: f32) -> f32 {
    let clamped = input.clamp(-1.0, 1.0);
    clamped / 2.0 - clamped * clamped * clamped / 24.0
}

/// Runtime noise oracle supplied by `mc-worldgen`'s `RandomState` for Nether.
pub trait NetherNoises {
    /// Column-hoisted state for `nether/base_3d_noise` (`old_blended_noise`).
    type BlendedCol;

    /// Prepare column-hoisted state for `nether/base_3d_noise` (`old_blended_noise`).
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol;

    /// Sample `old_blended_noise` at block `y` using column-hoisted state.
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32;

    /// Batch sample `nether/base_3d_noise` (`old_blended_noise`) at `(x, z)` for `ys: &[i32]`.
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]);
}

include!(concat!(env!("OUT_DIR"), "/overworld_aot.rs"));
include!(concat!(env!("OUT_DIR"), "/nether_aot.rs"));

// ---------------------------------------------------------------------------
// Vanilla 26.3 Overworld ore-vein point samplers (Target C)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OreVeinKind {
    Toggle,
    Mask,
    CopperDensity,
    IronDensity,
    Richness,
    Gap,
}

type Pos = (i32, i32, i32);
type LerpMemo = (Pos, [f32; 4], f32, f32);

/// Dense (4, 8) corner grid matching `crates/worldgen/src/density_sampler.rs::CornerGrid`.
#[derive(Clone, Debug)]
struct CornerGrid4x8 {
    origin: Pos,
    size: [usize; 3],
    values: Vec<f32>,
    overflow: HashMap<Pos, f32>,
}

impl CornerGrid4x8 {
    fn new() -> Self {
        Self {
            origin: (0, 0, 0),
            size: [0; 3],
            values: Vec::new(),
            overflow: HashMap::new(),
        }
    }

    fn reset(&mut self, min: Pos, height: i32) {
        self.origin = (min.0 & !3, min.1 & !7, min.2 & !3);
        self.size = [
            (((min.0 & 3) as usize + 15) >> 2) + 2,
            (((min.1 & 7) as usize + height.saturating_sub(1).max(0) as usize) >> 3) + 2,
            (((min.2 & 3) as usize + 15) >> 2) + 2,
        ];
        self.values.clear();
        self.overflow.clear();
    }

    #[inline(always)]
    fn index(&self, p: Pos) -> Option<usize> {
        let dx = p.0.checked_sub(self.origin.0)?;
        let dy = p.1.checked_sub(self.origin.1)?;
        let dz = p.2.checked_sub(self.origin.2)?;
        if (dx | dz) & 3 != 0 || dy & 7 != 0 {
            return None;
        }
        let (ix, iy, iz) = ((dx >> 2) as usize, (dy >> 3) as usize, (dz >> 2) as usize);
        let [nx, ny, nz] = self.size;
        (ix < nx && iy < ny && iz < nz).then(|| (iz * nx + ix) * ny + iy)
    }

    #[inline(always)]
    fn get_or_eval(&mut self, p: Pos, eval: impl FnOnce(Pos) -> f32) -> f32 {
        if let Some(i) = self.index(p) {
            if let Some(&v) = self.values.get(i) {
                if !v.is_nan() {
                    return v;
                }
            }
            let v = eval(p);
            if self.values.is_empty() {
                self.values.resize(self.size[0] * self.size[1] * self.size[2], f32::NAN);
            }
            self.values[i] = v;
            v
        } else if let Some(&v) = self.overflow.get(&p) {
            v
        } else {
            let v = eval(p);
            self.overflow.insert(p, v);
            v
        }
    }
}

#[derive(Clone, Debug)]
struct Interp4x8Cache {
    grid: CornerGrid4x8,
    lerps: Option<LerpMemo>,
}

impl Interp4x8Cache {
    fn new() -> Self {
        Self {
            grid: CornerGrid4x8::new(),
            lerps: None,
        }
    }

    fn reset(&mut self, origin: Pos, height: i32) {
        self.grid.reset(origin, height);
        self.lerps = None;
    }

    #[inline(always)]
    fn sample(&mut self, x: i32, y: i32, z: i32, mut eval_corner: impl FnMut(Pos) -> f32) -> f32 {
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return self.grid.get_or_eval((x, y, z), eval_corner);
        }
        let (x0, y0, z0) = (x - rx, y - ry, z - rz);
        let key = (x, y0, z0);
        let [v00, v10, v01, v11] = match self.lerps {
            Some((old, vals, _, _)) if old == key => vals,
            _ => {
                let ax = rx as f32 * 0.25f32;
                let c000 = self.grid.get_or_eval((x0, y0, z0), &mut eval_corner);
                let c100 = self.grid.get_or_eval((x0 + 4, y0, z0), &mut eval_corner);
                let c010 = self.grid.get_or_eval((x0, y0 + 8, z0), &mut eval_corner);
                let c110 = self.grid.get_or_eval((x0 + 4, y0 + 8, z0), &mut eval_corner);
                let c001 = self.grid.get_or_eval((x0, y0, z0 + 4), &mut eval_corner);
                let c101 = self.grid.get_or_eval((x0 + 4, y0, z0 + 4), &mut eval_corner);
                let c011 = self.grid.get_or_eval((x0, y0 + 8, z0 + 4), &mut eval_corner);
                let c111 = self.grid.get_or_eval((x0 + 4, y0 + 8, z0 + 4), &mut eval_corner);
                let vals = [
                    lerp_f32(ax, c000, c100),
                    lerp_f32(ax, c010, c110),
                    lerp_f32(ax, c001, c101),
                    lerp_f32(ax, c011, c111),
                ];
                let lo = vals[0].min(vals[1]).min(vals[2].min(vals[3]));
                let hi = vals[0].max(vals[1]).max(vals[2].max(vals[3]));
                self.lerps = Some((key, vals, lo, hi));
                vals
            }
        };
        let ay = ry as f32 * 0.125f32;
        let az = rz as f32 * 0.25f32;
        lerp_f32(az, lerp_f32(ay, v00, v10), lerp_f32(ay, v01, v11))
    }

    /// Returns `Some((lo, hi))` conservative bounds for the cached `(x, y0, z0)` slice
    /// when `(x, y, z)` is inside it, allowing callers to skip trilinear interpolation
    /// when the entire slice is strictly below/above a threshold.
    #[inline(always)]
    fn cached_slice_bounds(&self, x: i32, y: i32, z: i32) -> Option<(f32, f32)> {
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return None;
        }
        let key = (x, y - ry, z - rz);
        match self.lerps {
            Some((old, _, lo, hi)) if old == key => Some((lo, hi)),
            _ => None,
        }
    }
}

/// Chunk-local AOT sampler for vanilla Overworld `ore_vein/*` functions.
/// Matches `PointDensitySampler::for_surface` bit-for-bit with zero AST dispatch.
#[derive(Clone, Debug)]
pub struct OreVeinAotSampler {
    kind: OreVeinKind,
    toggle_interp: Interp4x8Cache,
    vein_a_interp: Interp4x8Cache,
    vein_b_interp: Interp4x8Cache,
    last_toggle: Option<(Pos, f32)>,
    last_mask: Option<(Pos, f32)>,
    chunk_origin: (i32, i32),
    /// 0 = unscanned, 1 = scanned & guaranteed zero veins in chunk, 2 = scanned & >=1 cell possible.
    chunk_scan_state: u8,
    /// Per-cell conservative vein presence for the 4×4×7 chunk band:
    /// index = ((cz_cell * 4 + cx_cell) * 8 + cy_cell).
    cell_possible: [u8; 4 * 4 * 8],
}

impl OreVeinAotSampler {
    pub fn new(kind: OreVeinKind) -> Self {
        Self {
            kind,
            toggle_interp: Interp4x8Cache::new(),
            vein_a_interp: Interp4x8Cache::new(),
            vein_b_interp: Interp4x8Cache::new(),
            last_toggle: None,
            last_mask: None,
            chunk_origin: (0, 0),
            chunk_scan_state: 0,
            cell_possible: [0; 4 * 4 * 8],
        }
    }

    pub fn reset(&mut self, origin: Pos, height: i32) {
        self.toggle_interp.reset(origin, height);
        self.vein_a_interp.reset(origin, height);
        self.vein_b_interp.reset(origin, height);
        self.last_toggle = None;
        self.last_mask = None;
        self.chunk_origin = (origin.0, origin.2);
        self.chunk_scan_state = 0;
    }

    /// Lazily evaluate all 5×5×8 `NOISE_ORE_VEININESS` corners for this chunk's active
    /// vein Y band (`[0..=56]` for copper, `[-64..=-8]` for iron) via SIMD `noise_column`,
    /// populate `toggle_interp.grid` directly (so subsequent `sample_toggle` calls hit
    /// cache with zero recomputation), and precompute exact 8-corner convex-hull pruning
    /// for the entire chunk + all 112 (4×4×7) cells.
    ///
    /// Returns `Some(false)` when guaranteed zero veins anywhere in the 16×16 chunk,
    /// `Some(true)` when at least one 4×8×4 cell can contain a vein, or `None` if this
    /// sampler is not `CopperDensity`/`IronDensity` or its origin is non-chunk-aligned.
    #[inline]
    pub fn chunk_has_any_vein<N: OverworldNoises>(&mut self, noises: &N) -> Option<bool> {
        let (is_iron, band_y0) = match self.kind {
            OreVeinKind::CopperDensity => (false, 0i32),
            OreVeinKind::IronDensity => (true, -64i32),
            _ => return None,
        };
        let (bx0, bz0) = self.chunk_origin;
        if (bx0 & 15) != 0 || (bz0 & 15) != 0 {
            return None;
        }
        if self.chunk_scan_state == 0 {
            self.scan_chunk_toggle(noises, is_iron, band_y0, bx0, bz0);
        }
        Some(self.chunk_scan_state == 2)
    }

    /// Fused chunk-wide `ore_veininess` toggle scan for BOTH Overworld copper (`[0..=56]`)
    /// and iron (`[-64..=-8]`) samplers in ONE 16-level `noise_column` pass per XZ corner,
    /// sharing the 16 chunk-border columns across adjacent chunks and skipping `grid.values`
    /// allocation/writes on the ~85% of chunks that contain no veins.
    pub fn scan_chunk_copper_iron_toggles<N: OverworldNoises>(
        noises: &N,
        copper: &mut Self,
        iron: &mut Self,
    ) -> Option<(bool, bool)> {
        if copper.kind != OreVeinKind::CopperDensity || iron.kind != OreVeinKind::IronDensity {
            return None;
        }
        let (bx0, bz0) = copper.chunk_origin;
        if iron.chunk_origin != (bx0, bz0) || (bx0 & 15) != 0 || (bz0 & 15) != 0 {
            return None;
        }
        if copper.chunk_scan_state != 0 && iron.chunk_scan_state != 0 {
            return Some((copper.chunk_scan_state == 2, iron.chunk_scan_state == 2));
        }
        let mut cols = [[0.0f32; 16]; 25];
        let mut iron_min = f32::INFINITY;
        let mut copper_max = f32::NEG_INFINITY;
        for gz in 0..5usize {
            let cz = bz0 + (gz as i32) * 4;
            let cz_scaled = cz as f64 * 1.5;
            for gx in 0..5usize {
                let cx = bx0 + (gx as i32) * 4;
                let idx = gz * 5 + gx;
                let is_border = gx == 0 || gx == 4 || gz == 0 || gz == 4;
                let col = &mut cols[idx];
                if is_border && let Some(cached) = noises.get_vein_border_col(cx, cz) {
                    *col = cached;
                } else {
                    noises.noise_column(NOISE_ORE_VEININESS, cx as f64 * 1.5, cz_scaled, -64, 8, 1.5, col);
                    if is_border {
                        noises.put_vein_border_col(cx, cz, col);
                    }
                }
                for gy in 0..8usize {
                    let v = col[gy];
                    if v < iron_min {
                        iron_min = v;
                    }
                }
                for gy in 8..16usize {
                    let v = col[gy];
                    if v > copper_max {
                        copper_max = v;
                    }
                }
            }
        }
        let has_copper = copper_max >= 0.399f32;
        if !has_copper {
            copper.chunk_scan_state = 1;
        } else {
            copper.populate_from_toggle_cols(&cols, false, 0, bx0, bz0);
        }
        let has_iron = iron_min <= -0.399f32;
        if !has_iron {
            iron.chunk_scan_state = 1;
        } else {
            iron.populate_from_toggle_cols(&cols, true, -64, bx0, bz0);
        }
        Some((has_copper, has_iron))
    }

    fn populate_from_toggle_cols(
        &mut self,
        cols: &[[f32; 16]; 25],
        is_iron: bool,
        band_y0: i32,
        bx0: i32,
        bz0: i32,
    ) {
        let y_off = if is_iron { 0usize } else { 8usize };
        let grid = &mut self.toggle_interp.grid;
        let total = grid.size[0] * grid.size[1] * grid.size[2];
        if grid.values.is_empty() && total > 0 {
            grid.values.resize(total, f32::NAN);
        }
        for gz in 0..5usize {
            let cz = bz0 + (gz as i32) * 4;
            for gx in 0..5usize {
                let cx = bx0 + (gx as i32) * 4;
                let col = &cols[gz * 5 + gx];
                for gy in 0..8usize {
                    let cy = band_y0 + (gy as i32) * 8;
                    if let Some(gi) = grid.index((cx, cy, cz)) {
                        grid.values[gi] = col[y_off + gy];
                    }
                }
            }
        }
        self.cell_possible.fill(0);
        for cz_c in 0..4usize {
            for cx_c in 0..4usize {
                let c00 = &cols[cz_c * 5 + cx_c];
                let c10 = &cols[cz_c * 5 + (cx_c + 1)];
                let c01 = &cols[(cz_c + 1) * 5 + cx_c];
                let c11 = &cols[(cz_c + 1) * 5 + (cx_c + 1)];
                let dst = (cz_c * 4 + cx_c) * 8;
                for cy_c in 0..7usize {
                    let y0 = y_off + cy_c;
                    let y1 = y0 + 1;
                    let possible = if !is_iron {
                        let hi = c00[y0]
                            .max(c10[y0])
                            .max(c01[y0].max(c11[y0]))
                            .max(c00[y1].max(c10[y1]).max(c01[y1].max(c11[y1])));
                        hi >= 0.399f32
                    } else {
                        let lo = c00[y0]
                            .min(c10[y0])
                            .min(c01[y0].min(c11[y0]))
                            .min(c00[y1].min(c10[y1]).min(c01[y1].min(c11[y1])));
                        lo <= -0.399f32
                    };
                    self.cell_possible[dst + cy_c] = u8::from(possible);
                }
            }
        }
        self.chunk_scan_state = 2;
    }

    fn scan_chunk_toggle<N: OverworldNoises>(
        &mut self,
        noises: &N,
        is_iron: bool,
        band_y0: i32,
        bx0: i32,
        bz0: i32,
    ) {
        let mut corners = [0.0f32; 5 * 5 * 8];
        let mut global_min = f32::INFINITY;
        let mut global_max = f32::NEG_INFINITY;
        for gz in 0..5usize {
            let cz = bz0 + (gz as i32) * 4;
            let cz_scaled = cz as f64 * 1.5;
            for gx in 0..5usize {
                let cx = bx0 + (gx as i32) * 4;
                let cx_scaled = cx as f64 * 1.5;
                let base = (gz * 5 + gx) * 8;
                let slice = &mut corners[base..base + 8];
                noises.noise_column(NOISE_ORE_VEININESS, cx_scaled, cz_scaled, band_y0, 8, 1.5, slice);
                for &v in slice.iter() {
                    if v < global_min {
                        global_min = v;
                    }
                    if v > global_max {
                        global_max = v;
                    }
                }
            }
        }
        let any_in_chunk = if !is_iron {
            global_max >= 0.399f32
        } else {
            global_min <= -0.399f32
        };
        if !any_in_chunk {
            self.chunk_scan_state = 1;
            return;
        }
        let grid = &mut self.toggle_interp.grid;
        let total = grid.size[0] * grid.size[1] * grid.size[2];
        if grid.values.is_empty() && total > 0 {
            grid.values.resize(total, f32::NAN);
        }
        for gz in 0..5usize {
            let cz = bz0 + (gz as i32) * 4;
            for gx in 0..5usize {
                let cx = bx0 + (gx as i32) * 4;
                let base = (gz * 5 + gx) * 8;
                for gy in 0..8usize {
                    let cy = band_y0 + (gy as i32) * 8;
                    if let Some(gi) = grid.index((cx, cy, cz)) {
                        grid.values[gi] = corners[base + gy];
                    }
                }
            }
        }
        self.cell_possible.fill(0);
        for cz_c in 0..4usize {
            for cx_c in 0..4usize {
                let c00 = (cz_c * 5 + cx_c) * 8;
                let c10 = (cz_c * 5 + (cx_c + 1)) * 8;
                let c01 = ((cz_c + 1) * 5 + cx_c) * 8;
                let c11 = ((cz_c + 1) * 5 + (cx_c + 1)) * 8;
                let dst = (cz_c * 4 + cx_c) * 8;
                for cy_c in 0..7usize {
                    let cy1 = cy_c + 1;
                    let possible = if !is_iron {
                        let hi = corners[c00 + cy_c]
                            .max(corners[c10 + cy_c])
                            .max(corners[c01 + cy_c].max(corners[c11 + cy_c]))
                            .max(
                                corners[c00 + cy1]
                                    .max(corners[c10 + cy1])
                                    .max(corners[c01 + cy1].max(corners[c11 + cy1])),
                            );
                        hi >= 0.399f32
                    } else {
                        let lo = corners[c00 + cy_c]
                            .min(corners[c10 + cy_c])
                            .min(corners[c01 + cy_c].min(corners[c11 + cy_c]))
                            .min(
                                corners[c00 + cy1]
                                    .min(corners[c10 + cy1])
                                    .min(corners[c01 + cy1].min(corners[c11 + cy1])),
                            );
                        lo <= -0.399f32
                    };
                    self.cell_possible[dst + cy_c] = u8::from(possible);
                }
            }
        }
        self.chunk_scan_state = 2;
    }

    /// Conservative check whether ANY block in the 8-block Y cell `[y0, y0 + 8)`
    /// (`y0 = y & !7`) at `(x, z)` can produce a positive ore-vein density.
    ///
    /// Mirrors `RuntimeOreVeinFast::cell_can_have_vein` (`EG6`) for vanilla
    /// Overworld `CopperDensity` and `IronDensity`; returns `None` for other kinds.
    /// Returns `Some(false)` only when guaranteed negative for all 8 Y levels.
    #[inline]
    pub fn cell_can_have_vein<N: OverworldNoises>(
        &mut self,
        noises: &N,
        x: i32,
        y0: i32,
        z: i32,
    ) -> Option<bool> {
        debug_assert_eq!(y0 & 7, 0);
        let (is_iron, y_min, y_max, band_y0) = match self.kind {
            OreVeinKind::CopperDensity => (false, 0.0f32, 50.0f32, 0i32),
            OreVeinKind::IronDensity => (true, -60.0f32, -8.0f32, -64i32),
            _ => return None,
        };
        let y_lo_f = y0.clamp(-4064, 4062) as f32;
        let y_hi_f = (y0 + 7).clamp(-4064, 4062) as f32;
        if y_hi_f < y_min || y_lo_f >= y_max {
            return Some(false);
        }
        // Fast O(1) chunk-wide + 4×8×4 cell convex-hull precheck when `(x, z)` is in-chunk.
        let (bx0, bz0) = self.chunk_origin;
        let dx = x.wrapping_sub(bx0);
        let dz = z.wrapping_sub(bz0);
        let cy_c = (y0.wrapping_sub(band_y0)) >> 3;
        if (bx0 & 15) == 0
            && (bz0 & 15) == 0
            && (dx as u32) < 16
            && (dz as u32) < 16
            && (cy_c as u32) < 7
        {
            if self.chunk_scan_state == 0 {
                self.scan_chunk_toggle(noises, is_iron, band_y0, bx0, bz0);
            }
            if self.chunk_scan_state == 1 {
                return Some(false);
            }
            let cell_idx = (((dz as usize) >> 2) * 4 + ((dx as usize) >> 2)) * 8 + (cy_c as usize);
            if self.cell_possible[cell_idx] == 0 {
                return Some(false);
            }
        }
        let z0 = z & !3;
        let key = (x, y0, z0);
        let (lo, hi) = match self.toggle_interp.lerps {
            Some((old, _, lo, hi)) if old == key => (lo, hi),
            _ => {
                // Force-populate `toggle_interp.lerps` via `y0 + 1` (guaranteed non-corner
                // because `y0 & 7 == 0`, so all 4 X-interpolated edges for `[y0, y0 + 8)` are cached).
                let _ = self.sample_toggle(noises, x, y0 + 1, z);
                match self.toggle_interp.lerps {
                    Some((old, _, lo, hi)) if old == key => (lo, hi),
                    _ => return Some(true),
                }
            }
        };
        Some(if !is_iron { hi >= 0.399f32 } else { lo <= -0.399f32 })
    }

    #[inline(always)]
    fn sample_toggle<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        let pos = (x, y, z);
        if let Some((k, v)) = self.last_toggle {
            if k == pos && !v.is_nan() {
                return v;
            }
        }
        let v = self.toggle_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEININESS, cx as f64 * 1.5, cy as f64 * 1.5, cz as f64 * 1.5)
            } else {
                0.0f32
            }
        });
        self.last_toggle = Some((pos, v));
        v
    }

    #[inline(always)]
    fn sample_vein_a<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        self.vein_a_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEIN_A, cx as f64 * 4.0, cy as f64 * 4.0, cz as f64 * 4.0)
            } else {
                1.0f32
            }
        })
    }

    #[inline(always)]
    fn sample_vein_b<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        self.vein_b_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEIN_B, cx as f64 * 4.0, cy as f64 * 4.0, cz as f64 * 4.0)
            } else {
                1.0f32
            }
        })
    }

    #[inline(always)]
    fn sample_mask<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        let pos = (x, y, z);
        if let Some((k, v)) = self.last_mask {
            if k == pos && !v.is_nan() {
                return v;
            }
        }
        let t = self.sample_toggle(noises, x, y, z);
        let v = if t >= -0.4f32 && t < 0.4f32 {
            -1.0f32
        } else {
            let a = self.sample_vein_a(noises, x, y, z).abs();
            let b = self.sample_vein_b(noises, x, y, z).abs();
            0.08f32 - a.max(b)
        };
        self.last_mask = Some((pos, v));
        v
    }

    #[inline]
    pub fn sample<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        match self.kind {
            OreVeinKind::Toggle => self.sample_toggle(noises, x, y, z),
            OreVeinKind::Mask => self.sample_mask(noises, x, y, z),
            OreVeinKind::CopperDensity => {
                let yf = y.clamp(-4064, 4062) as f32;
                if !(yf >= 0.0f32 && yf < 50.0f32) {
                    return -1.0f32;
                }
                if let Some((_, hi)) = self.toggle_interp.cached_slice_bounds(x, y, z) {
                    if hi < 0.399f32 {
                        return -1.0f32;
                    }
                }
                let t = self.sample_toggle(noises, x, y, z);
                let edge = clamp_f32((50.0f32 - yf).min(yf - 0.0f32), 0.0f32, 20.0f32);
                let mul = if edge == 0.0f32 { 0.0f32 } else { edge * 0.01f32 };
                let score = (t - 0.4f32) + (mul + -0.2f32);
                if !(score >= 0.0f32 && score < 1_000_000.0f32) {
                    return -1.0f32;
                }
                // score >= 0.0 already guarantees t >= 0.4 (outside [-0.4, 0.4)),
                // and if |vein_a| > 0.08 then 0.08 - max(|a|, |b|) < 0.0 without touching vein_b.
                let a = self.sample_vein_a(noises, x, y, z).abs();
                if 0.08f32 - a < 0.0f32 {
                    return -1.0f32;
                }
                let b = self.sample_vein_b(noises, x, y, z).abs();
                let m = 0.08f32 - a.max(b);
                if m >= 0.0f32 && m < 1_000_000.0f32 {
                    0.7f32
                } else {
                    -1.0f32
                }
            }
            OreVeinKind::IronDensity => {
                let yf = y.clamp(-4064, 4062) as f32;
                if !(yf >= -60.0f32 && yf < -8.0f32) {
                    return -1.0f32;
                }
                if let Some((lo, _)) = self.toggle_interp.cached_slice_bounds(x, y, z) {
                    if lo > -0.399f32 {
                        return -1.0f32;
                    }
                }
                let t = self.sample_toggle(noises, x, y, z);
                let edge = clamp_f32((-8.0f32 - yf).min(yf - -60.0f32), 0.0f32, 20.0f32);
                let mul = if edge == 0.0f32 { 0.0f32 } else { edge * 0.01f32 };
                let score = (-t - 0.4f32) + (mul + -0.2f32);
                if !(score >= 0.0f32 && score < 1_000_000.0f32) {
                    return -1.0f32;
                }
                let a = self.sample_vein_a(noises, x, y, z).abs();
                if 0.08f32 - a < 0.0f32 {
                    return -1.0f32;
                }
                let b = self.sample_vein_b(noises, x, y, z).abs();
                let m = 0.08f32 - a.max(b);
                if m >= 0.0f32 && m < 1_000_000.0f32 {
                    0.7f32
                } else {
                    -1.0f32
                }
            }
            OreVeinKind::Richness => {
                let c = clamp_f32(self.sample_toggle(noises, x, y, z).abs(), 0.4f32, 0.6f32);
                let p = if c == 0.0f32 { 0.0f32 } else { c * 1.0f32 };
                p + -0.3f32
            }
            OreVeinKind::Gap => {
                -0.3f32 - noises.noise(NOISE_ORE_GAP, x as f64, y as f64, z as f64)
            }
        }
    }
}
