//! `CollisionGetter.findFreePosition` (`CollisionGetter`) over voxel shapes: the free point of an allowed
//! box closest to a preferred point, computed by the same pipeline vanilla runs (`Shapes.or` folds the obstacles,
//! `Shapes.join(allowed, obstacles, ONLY_FIRST)`, then `VoxelShape.closestPointTo`). Every step is a port of the
//! voxel code (`Shapes`, `VoxelShape`, `BitSetDiscreteVoxelShape`), so the box list that
//! `closestPointTo` walks has vanilla's order, and an exact tie between two free points resolves to the same one.

use mc_data::math::{Aabb, Vec3};

/// `DoubleList` coordinates closer than this are one coordinate (`Shapes.createIndexMerger`'s epsilon).
const COORD_EPS: f64 = 1e-7;

/// A voxel shape: sorted coordinate lists per axis and the full cells between them. Cell `(x, y, z)` is at
/// `(x * ny + y) * nz + z`, where `nx = xs.len() - 1` and so on. The default value is the empty shape.
#[derive(Clone, Debug, Default, PartialEq)]
struct Voxels {
    xs: Vec<f64>,
    ys: Vec<f64>,
    zs: Vec<f64>,
    full: Vec<bool>,
}

#[derive(Clone, Copy)]
enum Op {
    Or,
    OnlyFirst,
}

impl Op {
    fn apply(self, a: bool, b: bool) -> bool {
        match self {
            Op::Or => a || b,
            Op::OnlyFirst => a && !b,
        }
    }
}

/// Sorted unique coordinates of two lists; a value within [`COORD_EPS`] of an earlier one is dropped.
fn merge_coords(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut all: Vec<f64> = a.iter().chain(b).copied().collect();
    all.sort_by(|p, q| p.partial_cmp(q).expect("voxel coordinates are finite"));
    let mut out: Vec<f64> = Vec::with_capacity(all.len());
    for v in all {
        if out.last().is_none_or(|last| v - last >= COORD_EPS) {
            out.push(v);
        }
    }
    out
}

/// The cell of `coords` (cells between consecutive coordinates) that contains `v`, if any.
fn cell_containing(coords: &[f64], v: f64) -> Option<usize> {
    if coords.len() < 2 || v < coords[0] || v >= coords[coords.len() - 1] {
        return None;
    }
    Some(coords.partition_point(|&c| c <= v) - 1)
}

impl Voxels {
    fn from_box(b: Aabb) -> Voxels {
        Voxels {
            xs: vec![b.min_x, b.max_x],
            ys: vec![b.min_y, b.max_y],
            zs: vec![b.min_z, b.max_z],
            full: vec![true],
        }
    }

    fn dims(&self) -> (usize, usize, usize) {
        (self.xs.len().saturating_sub(1), self.ys.len().saturating_sub(1), self.zs.len().saturating_sub(1))
    }

    fn is_empty(&self) -> bool {
        !self.full.iter().any(|&f| f)
    }

    /// `Shapes.joinUnoptimized` for the two ops the free search uses, with vanilla's early exits for empty operands.
    fn join_unoptimized(first: &Voxels, second: &Voxels, op: Op) -> Voxels {
        let first_only_matters = op.apply(true, false);
        let second_only_matters = op.apply(false, true);
        if first.is_empty() {
            return if second_only_matters { second.clone() } else { Voxels::default() };
        }
        if second.is_empty() {
            return if first_only_matters { first.clone() } else { Voxels::default() };
        }
        let xs = merge_coords(&first.xs, &second.xs);
        let ys = merge_coords(&first.ys, &second.ys);
        let zs = merge_coords(&first.zs, &second.zs);
        let (nx, ny, nz) = (xs.len().saturating_sub(1), ys.len().saturating_sub(1), zs.len().saturating_sub(1));
        let mut full = vec![false; nx * ny * nz];
        let (fx, fy, fz) = first.dims();
        let (sx, sy, sz) = second.dims();
        for x in 0..nx {
            let mx = xs[x] + 0.5 * (xs[x + 1] - xs[x]);
            let ax = cell_containing(&first.xs, mx);
            let bx = cell_containing(&second.xs, mx);
            for y in 0..ny {
                let my = ys[y] + 0.5 * (ys[y + 1] - ys[y]);
                let ay = cell_containing(&first.ys, my);
                let by = cell_containing(&second.ys, my);
                for z in 0..nz {
                    let mz = zs[z] + 0.5 * (zs[z + 1] - zs[z]);
                    let az = cell_containing(&first.zs, mz);
                    let bz = cell_containing(&second.zs, mz);
                    let a = matches!((ax, ay, az), (Some(i), Some(j), Some(k)) if i < fx && j < fy && k < fz
                        && first.full[(i * fy + j) * fz + k]);
                    let b = matches!((bx, by, bz), (Some(i), Some(j), Some(k)) if i < sx && j < sy && k < sz
                        && second.full[(i * sy + j) * sz + k]);
                    full[(x * ny + y) * nz + z] = op.apply(a, b);
                }
            }
        }
        Voxels { xs, ys, zs, full }
    }

    /// `VoxelShape.optimize`: the shape rebuilt from its own boxes, so its coordinates are the box edges.
    fn optimize(&self) -> Voxels {
        self.boxes()
            .into_iter()
            .fold(Voxels::default(), |acc, b| Voxels::join_unoptimized(&acc, &Voxels::from_box(b), Op::Or))
    }

    /// `Shapes.join`: `joinUnoptimized(...).optimize()`.
    fn join(first: &Voxels, second: &Voxels, op: Op) -> Voxels {
        Voxels::join_unoptimized(first, second, op).optimize()
    }

    /// `BitSetDiscreteVoxelShape.forAllBoxes(shape, consumer, mergeNeighbors = true)`: the greedy box decomposition in
    /// vanilla's order (y, then x, then z; a z-strip grows along x, then y).
    fn boxes(&self) -> Vec<Aabb> {
        let (nx, ny, nz) = self.dims();
        let mut s = self.full.clone();
        let idx = |x: usize, y: usize, z: usize| (x * ny + y) * nz + z;
        let is_full_wide = |s: &[bool], x: usize, y: usize, z: usize| x < nx && y < ny && z < nz && s[idx(x, y, z)];
        // `isZStripFull`: the cells `z` in `start_z..end_z` of column `(x, y)` are all full.
        let z_strip_full = |s: &[bool], start_z: usize, end_z: usize, x: usize, y: usize| {
            x < nx && y < ny && (start_z..end_z).all(|z| z < nz && s[idx(x, y, z)])
        };
        let xz_rect_full = |s: &[bool], start_x: usize, end_x: usize, start_z: usize, end_z: usize, y: usize| {
            (start_x..end_x).all(|x| z_strip_full(s, start_z, end_z, x, y))
        };
        let clear_z_strip = |s: &mut [bool], start_z: usize, end_z: usize, x: usize, y: usize| {
            for z in start_z..end_z {
                s[idx(x, y, z)] = false;
            }
        };
        let mut out = Vec::new();
        for y in 0..ny {
            for x in 0..nx {
                let mut last_start_z: Option<usize> = None;
                for z in 0..=nz {
                    if is_full_wide(&s, x, y, z) {
                        last_start_z.get_or_insert(z);
                        continue;
                    }
                    let Some(start_z) = last_start_z else {
                        continue;
                    };
                    let mut end_x = x;
                    let mut end_y = y;
                    clear_z_strip(&mut s, start_z, z, x, y);
                    while z_strip_full(&s, start_z, z, end_x + 1, y) {
                        clear_z_strip(&mut s, start_z, z, end_x + 1, y);
                        end_x += 1;
                    }
                    while xz_rect_full(&s, x, end_x + 1, start_z, z, end_y + 1) {
                        for cx in x..=end_x {
                            clear_z_strip(&mut s, start_z, z, cx, end_y + 1);
                        }
                        end_y += 1;
                    }
                    out.push(Aabb::new(
                        self.xs[x],
                        self.ys[y],
                        self.zs[start_z],
                        self.xs[end_x + 1],
                        self.ys[end_y + 1],
                        self.zs[z],
                    ));
                    last_start_z = None;
                }
            }
        }
        out
    }

    /// `VoxelShape.closestPointTo`: the nearest point of the shape's boxes, the first box winning an exact tie.
    fn closest_point_to(&self, point: Vec3) -> Option<Vec3> {
        if self.is_empty() {
            return None;
        }
        let mut best: Option<Vec3> = None;
        for b in self.boxes() {
            let c = Vec3::new(
                clamp(point.x, b.min_x, b.max_x),
                clamp(point.y, b.min_y, b.max_y),
                clamp(point.z, b.min_z, b.max_z),
            );
            let better = match best {
                None => true,
                Some(cur) => dist_sq(point, c) < dist_sq(point, cur),
            };
            if better {
                best = Some(c);
            }
        }
        best
    }
}

/// `Mth.clamp` (`Mth`).
fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else {
        value.min(max)
    }
}

/// `Vec3.distanceToSqr(Vec3)`: `dx*dx + dy*dy + dz*dz` in that order.
fn dist_sq(a: Vec3, b: Vec3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

/// `CollisionGetter.findFreePosition` (`CollisionGetter`): the free point closest to `preferred` inside
/// `allowed`, where a point is free when it lies outside every obstacle. `obstacles` are the block shapes already
/// inflated by half the moving box, in `getBlockCollisions` order. `None` when no point is free.
pub fn closest_free_point(allowed: Aabb, obstacles: &[Aabb], preferred: Vec3) -> Option<Vec3> {
    let mut expanded = Voxels::default();
    for &b in obstacles {
        expanded = Voxels::join(&expanded, &Voxels::from_box(b), Op::Or);
    }
    let free = Voxels::join(&Voxels::from_box(allowed), &expanded, Op::OnlyFirst);
    free.closest_point_to(preferred)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(c: f64, half: f64) -> Aabb {
        Aabb::new(c - half, c - half, c - half, c + half, c + half, c + half)
    }

    fn boxed(c: Vec3, half: f64) -> Aabb {
        Aabb::new(c.x - half, c.y - half, c.z - half, c.x + half, c.y + half, c.z + half)
    }

    #[test]
    fn free_point_is_the_preferred_point_when_nothing_covers_it() {
        let c = Vec3::new(0.3, 2.0, -0.7);
        let got = closest_free_point(boxed(c, 0.25), &[], c).expect("free");
        assert_eq!((got.x, got.y, got.z), (c.x, c.y, c.z));
    }

    /// The obstacle covers `x` from `c.x - 0.1234` on, so the closest free `x` is that boundary, which a 0.05 lattice
    /// misses.
    #[test]
    fn closest_point_is_the_exact_face_not_a_lattice_point() {
        let c = Vec3::new(0.0, 0.0, 0.0);
        let obstacle = Aabb::new(-0.1234, -2.0, -2.0, 2.0, 2.0, 2.0);
        let got = closest_free_point(cube(0.0, 0.25), &[obstacle], c).expect("free");
        assert_eq!(got.x, -0.1234);
        assert_eq!((got.y, got.z), (0.0, 0.0));
    }

    /// Two free slabs at the same distance from the centre: `x = -0.1` (box `[-0.25, -0.1]`) and `x = 0.1` (box
    /// `[0.1, 0.25]`). Vanilla walks the boxes in y-x-z order and keeps the first at an exact tie, so the lower one wins.
    #[test]
    fn exact_tie_resolves_to_the_first_box_in_vanilla_order() {
        let c = Vec3::new(0.0, 0.0, 0.0);
        let obstacle = Aabb::new(-0.1, -2.0, -2.0, 0.1, 2.0, 2.0);
        let got = closest_free_point(cube(0.0, 0.25), &[obstacle], c).expect("free");
        assert_eq!(got.x, -0.1);
    }

    #[test]
    fn fully_covered_allowed_box_has_no_free_point() {
        let c = Vec3::new(0.0, 0.0, 0.0);
        let obstacle = Aabb::new(-1.0, -1.0, -1.0, 1.0, 1.0, 1.0);
        assert_eq!(closest_free_point(cube(0.0, 0.25), &[obstacle], c), None);
    }

    /// The box decomposition covers exactly the full cells, each once.
    #[test]
    fn box_decomposition_covers_the_free_cells_once() {
        let allowed = Voxels::from_box(Aabb::new(0.0, 0.0, 0.0, 3.0, 2.0, 3.0));
        let hole = Voxels::from_box(Aabb::new(1.0, 0.0, 1.0, 2.0, 2.0, 2.0));
        let free = Voxels::join(&allowed, &hole, Op::OnlyFirst);
        let boxes = free.boxes();
        let volume: f64 = boxes.iter().map(|b| (b.max_x - b.min_x) * (b.max_y - b.min_y) * (b.max_z - b.min_z)).sum();
        assert_eq!(volume, 3.0 * 2.0 * 3.0 - 1.0 * 2.0 * 1.0);
        for (i, a) in boxes.iter().enumerate() {
            for b in &boxes[i + 1..] {
                let overlap = a.min_x < b.max_x && b.min_x < a.max_x
                    && a.min_y < b.max_y && b.min_y < a.max_y
                    && a.min_z < b.max_z && b.min_z < a.max_z;
                assert!(!overlap, "{a:?} overlaps {b:?}");
            }
        }
    }
}
