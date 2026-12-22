//! `AABB` helpers ported from `AABB`.
//!
//! [`mc_data::math::Aabb`] already provides `moved`, `intersects` (strict,
//! vanilla semantics) and `size`; this extension adds the remaining vanilla
//! operations used by movement and raycasts.

use mc_data::math::{Aabb, Vec3};

use crate::{Face, EPS};

/// Vanilla `AABB` operations missing from `mc-data`'s inherent impl.
pub trait AabbExt {
    /// `AABB.move(Vec3)` with a vector argument.
    fn moved_by(self, d: Vec3) -> Aabb;
    /// `AABB.inflate(x, y, z)` — symmetric expansion (negative shrinks).
    fn inflated(self, x: f64, y: f64, z: f64) -> Aabb;
    /// Uniform `inflate`.
    fn inflated_uniform(self, amount: f64) -> Aabb;
    /// `AABB.deflate` = `inflate(-x, -y, -z)`.
    fn deflated(self, x: f64, y: f64, z: f64) -> Aabb;
    /// `AABB.expandTowards(x, y, z)` — grows only the trailing side per axis
    /// (`x < 0` lowers `min_x`, `x > 0` raises `max_x`, zero is a no-op).
    fn expanded_towards(self, x: f64, y: f64, z: f64) -> Aabb;
    /// `expandTowards` with a vector argument.
    fn expanded_towards_vec(self, d: Vec3) -> Aabb;
    /// `AABB.contract` — the shrink twin of `expandTowards`.
    fn contracted(self, x: f64, y: f64, z: f64) -> Aabb;
    /// Per-axis sizes `(x, y, z)`.
    fn extents(self) -> (f64, f64, f64);
    /// `AABB.contains(Vec3)` — min-inclusive, max-exclusive.
    fn contains_point(self, p: Vec3) -> bool;
    /// Center point.
    fn center(self) -> Vec3;
    /// Ray-`AABB` slab clip, vanilla `AABB.clip(from, to)`.
    ///
    /// Returns `(hit_location, face)` with the smallest `0 < s < 1` across
    /// faces whose other two coordinates fall inside the face expanded by
    /// `1e-7`. Axes with `|d| <= 1e-7` are skipped (parallel rays never hit
    /// that pair). Face = the plane normal opposing travel (`+x` travel hits
    /// `min_x` → [`Face::West`]).
    fn clip(self, from: Vec3, to: Vec3) -> Option<(Vec3, Face)>;
}

impl AabbExt for Aabb {
    #[inline]
    fn moved_by(self, d: Vec3) -> Aabb {
        self.moved(d.x, d.y, d.z)
    }

    #[inline]
    fn inflated(self, x: f64, y: f64, z: f64) -> Aabb {
        Aabb::new(
            self.min_x - x,
            self.min_y - y,
            self.min_z - z,
            self.max_x + x,
            self.max_y + y,
            self.max_z + z,
        )
    }

    #[inline]
    fn inflated_uniform(self, amount: f64) -> Aabb {
        self.inflated(amount, amount, amount)
    }

    #[inline]
    fn deflated(self, x: f64, y: f64, z: f64) -> Aabb {
        self.inflated(-x, -y, -z)
    }

    #[inline]
    fn expanded_towards(self, x: f64, y: f64, z: f64) -> Aabb {
        let (mut min_x, mut max_x) = (self.min_x, self.max_x);
        let (mut min_y, mut max_y) = (self.min_y, self.max_y);
        let (mut min_z, mut max_z) = (self.min_z, self.max_z);
        if x < 0.0 {
            min_x += x;
        } else if x > 0.0 {
            max_x += x;
        }
        if y < 0.0 {
            min_y += y;
        } else if y > 0.0 {
            max_y += y;
        }
        if z < 0.0 {
            min_z += z;
        } else if z > 0.0 {
            max_z += z;
        }
        Aabb::new(min_x, min_y, min_z, max_x, max_y, max_z)
    }

    #[inline]
    fn expanded_towards_vec(self, d: Vec3) -> Aabb {
        self.expanded_towards(d.x, d.y, d.z)
    }

    #[inline]
    fn contracted(self, x: f64, y: f64, z: f64) -> Aabb {
        // Vanilla `AABB.contract`: `xa < 0 → minX -= xa` else `maxX -= xa`.
        let (mut min_x, mut max_x) = (self.min_x, self.max_x);
        let (mut min_y, mut max_y) = (self.min_y, self.max_y);
        let (mut min_z, mut max_z) = (self.min_z, self.max_z);
        if x < 0.0 {
            min_x -= x;
        } else {
            max_x -= x;
        }
        if y < 0.0 {
            min_y -= y;
        } else {
            max_y -= y;
        }
        if z < 0.0 {
            min_z -= z;
        } else {
            max_z -= z;
        }
        Aabb::new(min_x, min_y, min_z, max_x, max_y, max_z)
    }

    #[inline]
    fn extents(self) -> (f64, f64, f64) {
        (
            self.max_x - self.min_x,
            self.max_y - self.min_y,
            self.max_z - self.min_z,
        )
    }

    #[inline]
    fn contains_point(self, p: Vec3) -> bool {
        p.x >= self.min_x
            && p.x < self.max_x
            && p.y >= self.min_y
            && p.y < self.max_y
            && p.z >= self.min_z
            && p.z < self.max_z
    }

    #[inline]
    fn center(self) -> Vec3 {
        Vec3::new(
            (self.min_x + self.max_x) * 0.5,
            (self.min_y + self.max_y) * 0.5,
            (self.min_z + self.max_z) * 0.5,
        )
    }

    fn clip(self, from: Vec3, to: Vec3) -> Option<(Vec3, Face)> {
        // Vanilla `AABB.getDirection` + `clipPoint`: per-face parametric
        // `s = (plane - fromA) / dA`, keep the smallest `0 < s < best` whose
        // other two coords fall inside the face expanded by 1e-7.
        let dx = to.x - from.x;
        let dy = to.y - from.y;
        let dz = to.z - from.z;
        let mut best_s = 1.0f64;
        let mut face: Option<Face> = None;

        #[inline]
        fn consider(
            best_s: &mut f64,
            face: &mut Option<Face>,
            s: f64,
            b: f64,
            c: f64,
            min_b: f64,
            max_b: f64,
            min_c: f64,
            max_c: f64,
            f: Face,
        ) {
            if 0.0 < s
                && s < *best_s
                && min_b - EPS < b
                && b < max_b + EPS
                && min_c - EPS < c
                && c < max_c + EPS
            {
                *best_s = s;
                *face = Some(f);
            }
        }

        if dx > EPS {
            let s = (self.min_x - from.x) / dx;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.y + s * dy,
                from.z + s * dz,
                self.min_y,
                self.max_y,
                self.min_z,
                self.max_z,
                Face::West,
            );
        } else if dx < -EPS {
            let s = (self.max_x - from.x) / dx;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.y + s * dy,
                from.z + s * dz,
                self.min_y,
                self.max_y,
                self.min_z,
                self.max_z,
                Face::East,
            );
        }
        if dy > EPS {
            let s = (self.min_y - from.y) / dy;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.x + s * dx,
                from.z + s * dz,
                self.min_x,
                self.max_x,
                self.min_z,
                self.max_z,
                Face::Down,
            );
        } else if dy < -EPS {
            let s = (self.max_y - from.y) / dy;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.x + s * dx,
                from.z + s * dz,
                self.min_x,
                self.max_x,
                self.min_z,
                self.max_z,
                Face::Up,
            );
        }
        if dz > EPS {
            let s = (self.min_z - from.z) / dz;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.x + s * dx,
                from.y + s * dy,
                self.min_x,
                self.max_x,
                self.min_y,
                self.max_y,
                Face::North,
            );
        } else if dz < -EPS {
            let s = (self.max_z - from.z) / dz;
            consider(
                &mut best_s,
                &mut face,
                s,
                from.x + s * dx,
                from.y + s * dy,
                self.min_x,
                self.max_x,
                self.min_y,
                self.max_y,
                Face::South,
            );
        }

        face.map(|f| {
            (
                Vec3::new(
                    from.x + best_s * dx,
                    from.y + best_s * dy,
                    from.z + best_s * dz,
                ),
                f,
            )
        })
    }
}
