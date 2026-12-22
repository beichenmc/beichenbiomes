//! Face-occlusion shape math used by the light engine — a specialized port
//! of the `VoxelShape`/`Shapes` pieces that matter for lighting:
//!
//! - `BlockBehaviour.getOcclusionShape` → `mc_data`'s per-state AABB list
//!   (`BlockState::occlusion_shape()`).
//! - `VoxelShape.getFaceShape(direction)` → [`face_rects`]: the 2D coverage
//!   of the outermost shape slice on that face, as rectangles on the face
//!   plane (VoxelShape).
//! - `Shapes.faceShapeOccludes` → [`face_shape_occludes`]: does the union of
//!   two face coverages span the whole unit square (Shapes).
//! - `LightEngine.isEmptyShape` / `getOcclusionShape` / `shapeOccludes`
//!   (LightEngine).
//!
//! Vanilla performs the coverage test on the discrete voxel grid produced by
//! `IndexMerger` — equivalent to exact continuous coverage of the unit
//! square by the slice rectangles: any uncovered point must lie in an
//! uncovered arrangement cell (positive area), so sampling one midpoint per
//! merged-edge cell is exact.

use std::sync::OnceLock;
use mc_data::block::BlockState;
use mc_data::math::Aabb;
use rustc_hash::FxHashMap;

/// `Shapes.EPSILON` (Shapes) — `fuzzyEquals` tolerance.
pub const EPSILON: f64 = 1.0E-7;

/// Direction ordinal matching `Direction.values()` order
/// (`Direction`): down=0, up=1, north=2, south=3, west=4, east=5.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Dir {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

/// `Direction.values()` — propagation order in `PROPAGATION_DIRECTIONS`
/// (LightEngine).
pub const DIRS: [Dir; 6] = [Dir::Down, Dir::Up, Dir::North, Dir::South, Dir::West, Dir::East];

impl Dir {
    /// `getOpposite()` (Direction).
    #[inline]
    pub fn opposite(self) -> Dir {
        match self {
            Dir::Down => Dir::Up,
            Dir::Up => Dir::Down,
            Dir::North => Dir::South,
            Dir::South => Dir::North,
            Dir::West => Dir::East,
            Dir::East => Dir::West,
        }
    }

    /// `getStepX`/`getStepY`/`getStepZ`.
    #[inline]
    pub fn step(self) -> (i32, i32, i32) {
        match self {
            Dir::Down => (0, -1, 0),
            Dir::Up => (0, 1, 0),
            Dir::North => (0, 0, -1),
            Dir::South => (0, 0, 1),
            Dir::West => (-1, 0, 0),
            Dir::East => (1, 0, 0),
        }
    }

    /// `getAxis()` — the axis this face lies on (0=x, 1=y, 2=z).
    #[inline]
    pub fn axis(self) -> usize {
        match self {
            Dir::Down | Dir::Up => 1,
            Dir::North | Dir::South => 2,
            Dir::West | Dir::East => 0,
        }
    }

    /// `getAxisDirection() == POSITIVE`.
    #[inline]
    pub fn positive(self) -> bool {
        matches!(self, Dir::Up | Dir::South | Dir::East)
    }

    #[inline]
    pub fn ordinal(self) -> u8 {
        self as u8
    }

    #[inline(always)]
    pub(crate) fn from_ordinal(ord: u8) -> Self {
        match ord {
            0 => Dir::Down,
            1 => Dir::Up,
            2 => Dir::North,
            3 => Dir::South,
            4 => Dir::West,
            _ => Dir::East,
        }
    }
}

#[inline]
fn axis_min(b: &Aabb, axis: usize) -> f64 {
    [b.min_x, b.min_y, b.min_z][axis]
}

#[inline]
fn axis_max(b: &Aabb, axis: usize) -> f64 {
    [b.max_x, b.max_y, b.max_z][axis]
}

/// Compact 16-bit per-`BlockState` lighting descriptor precomputed once in
/// [`LIGHT_TABLE`]: replaces 3–4 `BlockState::physics()` + `occlusion_shape()`
/// indirections per BFS edge with a single L1-resident `u16` load.
///
/// Bit layout:
/// - `0..4`: `light_dampening` (0..=15)
/// - `4..8`: `light_emission` (0..=15)
/// - `8`: `is_empty_shape` (`!can_occlude || !use_shape_for_light_occlusion`)
/// - `9`: `is_full_cube` (`!is_empty_shape && is_full_cube(occlusion_shape)`)
/// - `10`: `use_shape_for_light_occlusion`
/// - `11`: `edge_occludes_always_as_bottom` (`dampening != 0 || face_up == FULL`)
/// - `12`: `full_down` (`face_down == FULL`)
/// - `13`: `has_partial_down` (`face_down` is partial, neither empty nor full)
/// - `14`: `has_partial_up` (`face_up` is partial, neither empty nor full)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightProps(u16);

impl LightProps {
    const AIR_DEFAULT: Self = Self(1 << 8);

    #[inline(always)]
    pub const fn dampening(self) -> u8 {
        (self.0 & 0xF) as u8
    }

    #[inline(always)]
    pub const fn opacity(self) -> i32 {
        let d = (self.0 & 0xF) as i32;
        if d > 1 { d } else { 1 }
    }

    #[inline(always)]
    pub const fn emission(self) -> u8 {
        ((self.0 >> 4) & 0xF) as u8
    }

    #[inline(always)]
    pub const fn is_empty_shape(self) -> bool {
        (self.0 & (1 << 8)) != 0
    }

    #[inline(always)]
    pub const fn is_full_cube(self) -> bool {
        (self.0 & (1 << 9)) != 0
    }

    #[inline(always)]
    pub const fn use_shape(self) -> bool {
        (self.0 & (1 << 10)) != 0
    }

    /// True if `edge_occludes(any_top, self)` is unconditionally `true`.
    #[inline(always)]
    pub const fn edge_occludes_always_as_bottom(self) -> bool {
        (self.0 & (1 << 11)) != 0
    }

    /// True if `occlusion_face(self, Dir::Down)` spans the entire unit square.
    #[inline(always)]
    pub const fn full_down(self) -> bool {
        (self.0 & (1 << 12)) != 0
    }

    /// True if `occlusion_face(self, Dir::Down)` is non-empty and not full.
    #[inline(always)]
    pub const fn has_partial_down(self) -> bool {
        (self.0 & (1 << 13)) != 0
    }

    /// True if `occlusion_face(self, Dir::Up)` is non-empty and not full.
    #[inline(always)]
    pub const fn has_partial_up(self) -> bool {
        (self.0 & (1 << 14)) != 0
    }

    /// True if this block has zero dampening and an empty occlusion shape —
    /// transparent to skylight and contributes nothing to `edge_occludes`.
    #[inline(always)]
    pub const fn is_sky_transparent(self) -> bool {
        (self.0 & 0xF) == 0 && (self.0 & (1 << 8)) != 0
    }
}

/// Face ID encoding inside `LightShapeTable`:
/// - `0`: empty face coverage
/// - `1`: full unit-square face coverage
/// - `2 + idx`: partial face coverage `partial_faces[idx]`
const FACE_EMPTY: u16 = 0;
const FACE_FULL: u16 = 1;
const FACE_PARTIAL_BASE: u16 = 2;

/// Maximum distinct partial face coverages for which we materialize the
/// symmetric `n * n` pairwise occlusion bitset (`512 * 512 / 8 = 32 KiB`).
/// Vanilla 26.4 has well under 100 distinct partial face coverages.
const MAX_PAIR_TABLE_PARTIALS: usize = 512;

pub(crate) struct LightShapeTable {
    props: Box<[LightProps]>,
    /// Index into `shaped_faces` for states that are neither empty-shape nor
    /// full-cube (`u16::MAX` otherwise).
    shaped_slot: Box<[u16]>,
    /// Per-shaped-state 6-direction face IDs (indexed by `Dir::ordinal()`).
    shaped_faces: Box<[[u16; 6]]>,
    /// Unique partial face coverages (`id - 2`).
    partial_faces: Vec<Box<[Rect]>>,
    /// Packed `n_partial * n_partial` occlusion bitset (non-empty iff
    /// `partial_faces.len() <= MAX_PAIR_TABLE_PARTIALS`).
    pair_occludes: Vec<u64>,
    pair_stride: usize,
}

impl LightShapeTable {
    fn build() -> Self {
        let count = mc_data::block::state_count();
        let mut props = Vec::with_capacity(count);
        let mut shaped_slot = vec![u16::MAX; count];
        let mut shaped_faces: Vec<[u16; 6]> = Vec::new();
        let mut partial_faces: Vec<Box<[Rect]>> = Vec::new();
        let mut partial_intern: FxHashMap<Vec<[u64; 4]>, u16> = FxHashMap::default();

        for id in 0..count {
            let state = BlockState(id as u16);
            let p = state.physics();
            let dampening = (p.light_dampening as u16) & 0xF;
            let emission = (p.light_emission as u16) & 0xF;
            let empty_shape = !p.can_occlude || !p.use_shape_for_light_occlusion;
            let use_shape = p.use_shape_for_light_occlusion;

            let mut bits = dampening | (emission << 4);
            if empty_shape {
                bits |= 1 << 8;
            }
            if use_shape {
                bits |= 1 << 10;
            }

            if empty_shape {
                if dampening != 0 {
                    bits |= 1 << 11;
                }
            } else {
                let shape = state.occlusion_shape();
                if is_full_cube(shape) {
                    bits |= (1 << 9) | (1 << 11) | (1 << 12);
                } else {
                    let mut faces = [FACE_EMPTY; 6];
                    for dir in DIRS {
                        let cover = face_cover(shape, dir);
                        let fid = if cover.full {
                            FACE_FULL
                        } else if cover.rects.is_empty() {
                            FACE_EMPTY
                        } else {
                            let mut key: Vec<[u64; 4]> = cover
                                .rects
                                .iter()
                                .map(|r| [r.u_min.to_bits(), r.v_min.to_bits(), r.u_max.to_bits(), r.v_max.to_bits()])
                                .collect();
                            key.sort_unstable();
                            key.dedup();
                            if let Some(&existing) = partial_intern.get(&key) {
                                existing
                            } else {
                                let idx = partial_faces.len();
                                let fid = (FACE_PARTIAL_BASE as usize + idx) as u16;
                                partial_faces.push(cover.rects.into_boxed_slice());
                                partial_intern.insert(key, fid);
                                fid
                            }
                        };
                        faces[dir.ordinal() as usize] = fid;
                    }
                    let down = faces[Dir::Down.ordinal() as usize];
                    let up = faces[Dir::Up.ordinal() as usize];
                    if dampening != 0 || up == FACE_FULL {
                        bits |= 1 << 11;
                    }
                    if down == FACE_FULL {
                        bits |= 1 << 12;
                    } else if down >= FACE_PARTIAL_BASE {
                        bits |= 1 << 13;
                    }
                    if up >= FACE_PARTIAL_BASE {
                        bits |= 1 << 14;
                    }
                    let slot = shaped_faces.len();
                    debug_assert!(slot < u16::MAX as usize);
                    shaped_slot[id] = slot as u16;
                    shaped_faces.push(faces);
                }
            }

            props.push(LightProps(bits));
        }

        let n = partial_faces.len();
        let (pair_occludes, pair_stride) = if n <= MAX_PAIR_TABLE_PARTIALS {
            let total_bits = n * n;
            let mut bits = vec![0u64; (total_bits + 63) / 64];
            for a in 0..n {
                for b in a..n {
                    let occ = covers_unit_square(
                        partial_faces[a].iter().copied().chain(partial_faces[b].iter().copied()),
                    );
                    if occ {
                        let i1 = a * n + b;
                        bits[i1 >> 6] |= 1u64 << (i1 & 63);
                        let i2 = b * n + a;
                        bits[i2 >> 6] |= 1u64 << (i2 & 63);
                    }
                }
            }
            (bits, n)
        } else {
            (Vec::new(), 0)
        };

        Self {
            props: props.into_boxed_slice(),
            shaped_slot: shaped_slot.into_boxed_slice(),
            shaped_faces: shaped_faces.into_boxed_slice(),
            partial_faces,
            pair_occludes,
            pair_stride,
        }
    }

    #[inline(always)]
    pub(crate) fn props(&self, state: BlockState) -> LightProps {
        self.props.get(state.0 as usize).copied().unwrap_or(LightProps::AIR_DEFAULT)
    }

    #[inline(always)]
    pub(crate) fn shape_occludes_from_empty_fast(
        &self,
        to: BlockState,
        tp: LightProps,
        dir: Dir,
    ) -> bool {
        if tp.is_empty_shape() {
            return false;
        }
        if tp.is_full_cube() {
            return true;
        }
        self.face_id(to, tp, dir.opposite()) == FACE_FULL
    }

    #[inline(always)]
    pub(crate) fn shape_occludes_with_props_fast(
        &self,
        from: BlockState,
        fp: LightProps,
        to: BlockState,
        tp: LightProps,
        dir: Dir,
    ) -> bool {
        if fp.is_empty_shape() && tp.is_empty_shape() {
            return false;
        }
        if fp.is_full_cube() || tp.is_full_cube() {
            return true;
        }
        let fa = self.face_id(from, fp, dir);
        let fb = self.face_id(to, tp, dir.opposite());
        if fa == FACE_FULL || fb == FACE_FULL {
            return true;
        }
        if fa == FACE_EMPTY || fb == FACE_EMPTY {
            return false;
        }
        self.partials_occlude(fa, fb)
    }

    #[inline(always)]
    fn face_id(&self, state: BlockState, props: LightProps, dir: Dir) -> u16 {
        if props.is_empty_shape() {
            return FACE_EMPTY;
        }
        if props.is_full_cube() {
            return FACE_FULL;
        }
        let slot = self.shaped_slot.get(state.0 as usize).copied().unwrap_or(u16::MAX);
        if slot == u16::MAX {
            FACE_EMPTY
        } else {
            self.shaped_faces[slot as usize][dir.ordinal() as usize]
        }
    }

    #[inline(always)]
    fn partials_occlude(&self, fa: u16, fb: u16) -> bool {
        let a = (fa - FACE_PARTIAL_BASE) as usize;
        let b = (fb - FACE_PARTIAL_BASE) as usize;
        if self.pair_stride != 0 {
            let bit = a * self.pair_stride + b;
            (self.pair_occludes[bit >> 6] & (1u64 << (bit & 63))) != 0
        } else {
            covers_unit_square(
                self.partial_faces[a]
                    .iter()
                    .copied()
                    .chain(self.partial_faces[b].iter().copied()),
            )
        }
    }
}

#[inline(always)]
pub(crate) fn light_table() -> &'static LightShapeTable {
    static TABLE: OnceLock<LightShapeTable> = OnceLock::new();
    TABLE.get_or_init(LightShapeTable::build)
}

/// Fast O(1) lookup of precomputed lighting properties for `state`.
#[inline(always)]
pub fn light_props(state: BlockState) -> LightProps {
    light_table().props(state)
}

/// `LightEngine.isEmptyShape` (LightEngine): non-occluding states and
/// occluding states that don't opt into shaped occlusion contribute nothing.
#[inline(always)]
pub fn is_empty_shape(state: BlockState) -> bool {
    light_table().props(state).is_empty_shape()
}

/// A 2D rectangle on the face plane (the two axes perpendicular to the face
/// normal), in 0..1 shape space. (u, v) = the two axes in ascending axis
/// order (x<y<z minus the face axis).
#[derive(Clone, Copy, Debug)]
struct Rect {
    u_min: f64,
    v_min: f64,
    u_max: f64,
    v_max: f64,
}

/// Coverage of one face of a shape: the rectangles of
/// `VoxelShape.getFaceShape(direction)`. `full` caches whether the coverage
/// spans the entire unit square (`face == Shapes.block()`).
struct FaceCover {
    rects: Vec<Rect>,
    full: bool,
}

/// Sorted unique coordinate list of the AABB union along `axis`
/// (`ArrayVoxelShape`'s `getCoords`/`IndexMerger` coordinate list).
fn axis_coords(shape: &[Aabb], axis: usize) -> Vec<f64> {
    let mut coords = Vec::with_capacity(shape.len() * 2);
    for b in shape {
        coords.push(axis_min(b, axis));
        coords.push(axis_max(b, axis));
    }
    coords.sort_by(f64::total_cmp);
    coords.dedup();
    coords
}

/// `VoxelShape.isCubeLikeAlong(axis)` (VoxelShape): the shape spans
/// 0..1 along the axis with a single voxel interval.
fn cube_like_along(coords: &[f64], axis_len: usize) -> bool {
    coords.len() == 2
        && (coords[0]).abs() < EPSILON
        && (coords[1] - 1.0).abs() < EPSILON
        && {
            let _ = axis_len;
            true
        }
}

/// `VoxelShape.findIndex` (VoxelShape): index of the voxel cell
/// containing `coord` — `binarySearch`-equivalent on the sorted coord list:
/// first index with `coord < coords[i]`, minus 1. Returns `usize::MAX` for
/// the vanilla `-1` out-of-range result.
fn find_index(coords: &[f64], coord: f64) -> Option<usize> {
    // First index i in [0, coords.len()) where coord < coords[i].
    let i = coords.partition_point(|&c| coord >= c);
    if i == 0 {
        // coord < coords[0] → vanilla index -1 → empty slice.
        return None;
    }
    let p = i - 1;
    // Cells are [0, coords.len()-1); index == coords.len()-1 is out of range.
    if p >= coords.len() - 1 {
        return None;
    }
    Some(p)
}

/// Face coverage of an occlusion shape (`state.occlusion_shape()`) on
/// `dir`. Empty shape → empty coverage.
fn face_cover(shape: &[Aabb], dir: Dir) -> FaceCover {
    let axis = dir.axis();
    let (u_axis, v_axis) = match axis {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    };
    let coords = axis_coords(shape, axis);
    let mut rects = Vec::new();

    if cube_like_along(&coords, shape.len()) {
        // `calculateFace` returns `this` — coverage = the projection of every
        // box onto the face plane (VoxelShape).
        for b in shape {
            rects.push(Rect {
                u_min: axis_min(b, u_axis),
                v_min: axis_min(b, v_axis),
                u_max: axis_max(b, u_axis),
                v_max: axis_max(b, v_axis),
            });
        }
    } else {
        // Slice at the face boundary: positive → cell containing 1-eps,
        // negative → cell containing 0+eps (VoxelShape).
        let coord = if dir.positive() { 1.0 - EPSILON } else { EPSILON };
        let Some(p) = find_index(&coords, coord) else {
            return FaceCover { rects, full: false };
        };
        let lo = coords[p];
        let hi = coords[p + 1];
        // A box fills the slice row when it spans the whole slice voxel
        // along the face axis (closed-interval containment, matching
        // `BitSetDiscreteVoxelShape.isFullWide` on the voxel grid).
        for b in shape {
            if axis_min(b, axis) <= lo && axis_max(b, axis) >= hi {
                rects.push(Rect {
                    u_min: axis_min(b, u_axis),
                    v_min: axis_min(b, v_axis),
                    u_max: axis_max(b, u_axis),
                    v_max: axis_max(b, v_axis),
                });
            }
        }
    }

    let full = covers_unit_square(rects.iter().copied());
    FaceCover { rects, full }
}

/// Exact test: do `rects` cover the closed unit square? Evaluated on the
/// arrangement of all rect edges — coverage within each grid cell is
/// constant, so sampling midpoints decides it (equivalent to vanilla's
/// `joinIsNotEmpty` over the merged voxel grid).
fn covers_unit_square(rects: impl Iterator<Item = Rect>) -> bool {
    let rects: Vec<Rect> = rects.collect();
    if rects.is_empty() {
        return false;
    }
    let mut us = vec![0.0, 1.0];
    let mut vs = vec![0.0, 1.0];
    for r in &rects {
        us.push(r.u_min.clamp(0.0, 1.0));
        us.push(r.u_max.clamp(0.0, 1.0));
        vs.push(r.v_min.clamp(0.0, 1.0));
        vs.push(r.v_max.clamp(0.0, 1.0));
    }
    us.sort_by(f64::total_cmp);
    us.dedup();
    vs.sort_by(f64::total_cmp);
    vs.dedup();
    for w in us.windows(2) {
        for h in vs.windows(2) {
            let mu = (w[0] + w[1]) * 0.5;
            let mv = (h[0] + h[1]) * 0.5;
            if mu < EPSILON || mv < EPSILON || mu > 1.0 - EPSILON || mv > 1.0 - EPSILON {
                // Degenerate sliver cell (possible when an edge sits ~exactly
                // on the boundary); coverage of measure-zero cells cannot be
                // observed by the discrete grid either — skip.
                continue;
            }
            let covered = rects.iter().any(|r| {
                r.u_min <= mu && r.u_max >= mu && r.v_min <= mv && r.v_max >= mv
            });
            if !covered {
                return false;
            }
        }
    }
    true
}

/// `LightEngine.getOcclusionShape` (LightEngine) as a face coverage:
/// `isEmptyShape` → empty, else the face slice of `occlusion_shape()`.
#[cfg(test)]
fn occlusion_face_reference(state: BlockState, dir: Dir) -> FaceCover {
    let p = state.physics();
    if !p.can_occlude || !p.use_shape_for_light_occlusion {
        return FaceCover { rects: Vec::new(), full: false };
    }
    face_cover(state.occlusion_shape(), dir)
}

/// `shape_occludes` when the caller has already fetched [`LightProps`] for both
/// sides (`from`, `to`). Performs zero heap allocations and zero float math.
#[inline(always)]
pub fn shape_occludes_with_props(
    from: BlockState,
    fp: LightProps,
    to: BlockState,
    tp: LightProps,
    dir: Dir,
) -> bool {
    if fp.is_empty_shape() && tp.is_empty_shape() {
        return false;
    }
    if fp.is_full_cube() || tp.is_full_cube() {
        return true;
    }
    let table = light_table();
    let fa = table.face_id(from, fp, dir);
    let fb = table.face_id(to, tp, dir.opposite());
    if fa == FACE_FULL || fb == FACE_FULL {
        return true;
    }
    if fa == FACE_EMPTY || fb == FACE_EMPTY {
        return false;
    }
    table.partials_occlude(fa, fb)
}

/// Specialized `shape_occludes` when `from` is known to have an empty occlusion
/// shape (`is_from_empty_shape` queue bit set): true iff `to`'s opposite face
/// spans the full unit square.
#[inline(always)]
pub fn shape_occludes_from_empty(to: BlockState, tp: LightProps, dir: Dir) -> bool {
    if tp.is_empty_shape() {
        return false;
    }
    if tp.is_full_cube() {
        return true;
    }
    light_table().face_id(to, tp, dir.opposite()) == FACE_FULL
}

/// `LightEngine.shapeOccludes` (LightEngine) =
/// `Shapes.faceShapeOccludes(fromFace, toFace)` where `fromFace` is the
/// `dir` face of `from` and `toFace` the `dir.opposite()` face of `to`.
#[inline(always)]
pub fn shape_occludes(from: BlockState, to: BlockState, dir: Dir) -> bool {
    let table = light_table();
    let fp = table.props(from);
    let tp = table.props(to);
    shape_occludes_with_props(from, fp, to, tp, dir)
}

/// `LightEngine.getLightDampeningInto` (`LightEngine`): the
/// dampening a light ray pays crossing the `dir` face between `from` and
/// `to` — `simple_opacity` (the `to` state's `getLightDampening`) when the
/// merged face leaves the plane open, 16 when it occludes.
#[inline(always)]
pub fn light_dampening_into(
    from: BlockState,
    to: BlockState,
    dir: Dir,
    simple_opacity: i32,
) -> i32 {
    let table = light_table();
    let fp = table.props(from);
    let tp = table.props(to);
    if fp.is_empty_shape() && tp.is_empty_shape() {
        simple_opacity
    } else if shape_occludes_with_props(from, fp, to, tp, dir) {
        16
    } else {
        simple_opacity
    }
}

/// Is `shape` a single unit-cube AABB (`Shapes.block()`)? Compared with a
/// small epsilon slack — generator AABBs are exact 0/1 floats.
#[inline]
fn is_full_cube(shape: &[Aabb]) -> bool {
    matches!(
        shape,
        [b] if b.min_x <= 0.0
            && b.min_y <= 0.0
            && b.min_z <= 0.0
            && b.max_x >= 1.0
            && b.max_y >= 1.0
            && b.max_z >= 1.0
    )
}

/// `LightEngine.hasDifferentLightProperties` (LightEngine).
#[inline(always)]
pub fn has_different_light_properties(old: BlockState, new: BlockState) -> bool {
    if new == old {
        return false;
    }
    let table = light_table();
    let o = table.props(old);
    let n = table.props(new);
    n.dampening() != o.dampening()
        || n.emission() != o.emission()
        || n.use_shape()
        || o.use_shape()
}

/// `LightEngine.getOpacity` (LightEngine).
#[inline(always)]
pub fn opacity(state: BlockState) -> i32 {
    light_table().props(state).opacity()
}

/// Fast `edge_occludes` using already-fetched [`LightProps`].
#[inline(always)]
pub fn edge_occludes_with_props(
    top: BlockState,
    tp: LightProps,
    bottom: BlockState,
    bp: LightProps,
) -> bool {
    if bp.edge_occludes_always_as_bottom() || tp.full_down() {
        return true;
    }
    if !tp.has_partial_down() || !bp.has_partial_up() {
        return false;
    }
    let table = light_table();
    let fa = table.face_id(top, tp, Dir::Down);
    let fb = table.face_id(bottom, bp, Dir::Up);
    table.partials_occlude(fa, fb)
}

/// `ChunkSkyLightSources.isEdgeOccluded` (ChunkSkyLightSources):
/// the edge between `top` and `bottom` blocks sky light when `bottom` has
/// nonzero dampening or the facing faces tile the shared square.
#[inline(always)]
pub fn edge_occludes(top: BlockState, bottom: BlockState) -> bool {
    let table = light_table();
    let bp = table.props(bottom);
    if bp.edge_occludes_always_as_bottom() {
        return true;
    }
    let tp = table.props(top);
    edge_occludes_with_props(top, tp, bottom, bp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_occludes_reference(from: BlockState, to: BlockState, dir: Dir) -> bool {
        let a = occlusion_face_reference(from, dir);
        let b = occlusion_face_reference(to, dir.opposite());
        if a.full || b.full {
            return true;
        }
        if a.rects.is_empty() && b.rects.is_empty() {
            return false;
        }
        covers_unit_square(a.rects.iter().copied().chain(b.rects.iter().copied()))
    }

    fn edge_occludes_reference(top: BlockState, bottom: BlockState) -> bool {
        if bottom.physics().light_dampening != 0 {
            return true;
        }
        let a = occlusion_face_reference(top, Dir::Down);
        let b = occlusion_face_reference(bottom, Dir::Up);
        if a.full || b.full {
            return true;
        }
        if a.rects.is_empty() && b.rects.is_empty() {
            return false;
        }
        covers_unit_square(a.rects.iter().copied().chain(b.rects.iter().copied()))
    }

    #[test]
    fn light_props_and_shape_lut_match_reference_bit_for_bit() {
        let table = light_table();
        let count = mc_data::block::state_count();
        assert_eq!(table.props.len(), count);
        assert!(
            table.pair_stride > 0 || table.partial_faces.is_empty(),
            "expected compact pairwise partial-face table (partial_faces={})",
            table.partial_faces.len()
        );

        let mut shaped_samples = Vec::new();
        for id in 0..count {
            let st = BlockState(id as u16);
            let p = st.physics();
            let lp = light_props(st);
            assert_eq!(lp.dampening(), p.light_dampening, "dampening mismatch at {id}");
            assert_eq!(lp.opacity(), (p.light_dampening as i32).max(1), "opacity mismatch at {id}");
            assert_eq!(lp.emission(), p.light_emission, "emission mismatch at {id}");
            assert_eq!(
                lp.is_empty_shape(),
                !p.can_occlude || !p.use_shape_for_light_occlusion,
                "is_empty_shape mismatch at {id}"
            );
            assert_eq!(lp.use_shape(), p.use_shape_for_light_occlusion, "use_shape mismatch at {id}");
            if !lp.is_empty_shape() && !lp.is_full_cube() && shaped_samples.len() < 120 {
                shaped_samples.push(st);
            }
        }
        // Include air, stone, glass, leaves, water so all categories are cross-checked.
        for name in [
            "minecraft:air",
            "minecraft:stone",
            "minecraft:glass",
            "minecraft:oak_leaves",
            "minecraft:water",
            "minecraft:oak_slab",
            "minecraft:oak_stairs",
            "minecraft:oak_fence",
            "minecraft:snow",
        ] {
            if let Some(b) = mc_data::block::Block::from_name(name) {
                shaped_samples.push(b.default_state());
            }
        }

        for &a in &shaped_samples {
            let ap = light_props(a);
            for &b in &shaped_samples {
                let bp = light_props(b);
                assert_eq!(
                    edge_occludes(a, b),
                    edge_occludes_reference(a, b),
                    "edge_occludes mismatch for {a:?} -> {b:?}"
                );
                assert_eq!(
                    has_different_light_properties(a, b),
                    a != b
                        && (a.physics().light_dampening != b.physics().light_dampening
                            || a.physics().light_emission != b.physics().light_emission
                            || a.physics().use_shape_for_light_occlusion
                            || b.physics().use_shape_for_light_occlusion),
                    "has_different_light_properties mismatch for {a:?} -> {b:?}"
                );
                for dir in DIRS {
                    assert_eq!(
                        shape_occludes(a, b, dir),
                        shape_occludes_reference(a, b, dir),
                        "shape_occludes mismatch for {a:?} -> {b:?} ({dir:?})"
                    );
                    if ap.is_empty_shape() {
                        assert_eq!(
                            shape_occludes_from_empty(b, bp, dir),
                            shape_occludes_reference(a, b, dir),
                            "shape_occludes_from_empty mismatch for {b:?} ({dir:?})"
                        );
                    }
                }
            }
        }
    }
}
