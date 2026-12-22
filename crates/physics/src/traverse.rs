//! Block-traversal primitives for the `GhastMoveControl` flight path
//! (`BlockGetter` —
//! `traverseBlocks`, `forEachBlockIntersectedBetween`,
//! `addCollisionsAlongTravel` — and the `Entity` flight helpers
//! `Entity`).
//!
//! The vanilla traversal walks the voxel grid between two points in
//! DDA order and reports every cell an entity's box intersects along
//! the way. Ghast flight (`Ghast.GhastMoveControl.canReach`) is the
//! only 26.1.2 consumer; the helpers are written against
//! [`crate::BlockGetter`] so any world view can drive them.
use crate::{BlockGetter, AabbExt};
use mc_data::math::{Aabb, BlockPos, Vec3};
/// Vanilla `Mth.sign(double)` (`Mth`): `0` for zero, `±1`
/// otherwise.
#[inline]
fn sign(d: f64) -> i32 {
    if d == 0.0 {
        0
    } else if d > 0.0 {
        1
    } else {
        -1
    }
}

/// Vanilla `Mth.frac(double)` — `num - floor(num)` (floor, not
/// truncation, so negative coordinates wrap correctly).
#[inline]
fn frac(n: f64) -> f64 {
    n - n.floor()
}

/// Vanilla `Mth.floor` for `f64`.
#[inline]
fn floor_i(n: f64) -> i32 {
    n.floor() as i32
}

/// `Direction.axisStepOrder(direction)` — `Y`-first, then the
/// `ZX`/`XZ` pair ordered by the horizontal components
/// (`Direction`). Returns the three axes in visit
/// order as `(x, y, z)` components of a unit vector each — the
/// caller indexes them by position, matching vanilla's
/// `firstVisitAxis`/`secondVisitAxis`/`thirdVisitAxis`.
fn axis_step_order(d: Vec3) -> [Vec3; 3] {
    const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    const Y: Vec3 = Vec3::new(0.0, 1.0, 0.0);
    const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    // |x| < |z| → YZX else YXZ (the `get(x)/set` picks below
    // follow `Direction.Axis.choose(diffX, diffY, diffZ)`).
    if d.x.abs() < d.z.abs() {
        [Y, Z, X]
    } else {
        [Y, X, Z]
    }
}

/// The axis component of `d` on `axis` (vanilla
/// `Vec3.get(Direction.Axis)`).
fn axis_component(d: Vec3, axis: Vec3) -> f64 {
    d.x * axis.x + d.y * axis.y + d.z * axis.z
}

/// `BlockPos.betweenCornersInDirection(min…max, direction)`
/// (`BlockPos`) — a materialised walk over the box
/// corners starting at the corner nearest the travel direction,
/// stepping the three axes in `axisStepOrder` order.
///
/// Vanilla yields an `Iterable` (lazily, `betweenClosed`-style
/// iteration); the ghast's boxes are at most a few cells wide, so
/// the materialised `Vec` preserves the exact visit order without
/// changing observable behavior.
pub fn between_corners_in_direction(
    first: (i32, i32, i32),
    second: (i32, i32, i32),
    direction: Vec3,
) -> Vec<BlockPos> {
    let (min_x, min_y, min_z) = (
        first.0.min(second.0),
        first.1.min(second.1),
        first.2.min(second.2),
    );
    let (max_x, max_y, max_z) = (
        first.0.max(second.0),
        first.1.max(second.1),
        first.2.max(second.2),
    );
    let (diff_x, diff_y, diff_z) = (max_x - min_x, max_y - min_y, max_z - min_z);
    // Start corner: the corner in the travel direction
    // (`direction.get(axis) >= 0 ? min : max`).
    let start_x = if direction.x >= 0.0 { min_x } else { max_x };
    let start_y = if direction.y >= 0.0 { min_y } else { max_y };
    let start_z = if direction.z >= 0.0 { min_z } else { max_z };

    let axes = axis_step_order(direction);
    // `firstVisitDir.getStepX()` etc: +1 when the axis component
    // is non-negative, -1 otherwise (`axis.getPositive()/getNegative`).
    let step_of = |axis: Vec3| {
        let c = axis_component(direction, axis);
        let s = if c >= 0.0 { 1.0 } else { -1.0 };
        Vec3::new(axis.x * s, axis.y * s, axis.z * s)
    };
    let first_step = step_of(axes[0]);
    let second_step = step_of(axes[1]);
    let third_step = step_of(axes[2]);
    let diff = Vec3::new(diff_x as f64, diff_y as f64, diff_z as f64);
    let first_max = axis_component(diff, axes[0]).abs() as i32;
    let second_max = axis_component(diff, axes[1]).abs() as i32;
    let third_max = axis_component(diff, axes[2]).abs() as i32;

    // `AbstractIterator.computeNext` (`BlockPos`): the
    // third index rolls over first, then the second, then the first.
    let mut out = Vec::new();
    let (mut i1, mut i2, mut i3) = (0, 0, 0);
    loop {
        out.push(BlockPos::new(
            start_x + (first_step.x * i1 as f64 + second_step.x * i2 as f64 + third_step.x * i3 as f64) as i32,
            start_y + (first_step.y * i1 as f64 + second_step.y * i2 as f64 + third_step.y * i3 as f64) as i32,
            start_z + (first_step.z * i1 as f64 + second_step.z * i2 as f64 + third_step.z * i3 as f64) as i32,
        ));
        if i3 < third_max {
            i3 += 1;
        } else if i2 < second_max {
            i2 += 1;
            i3 = 0;
        } else if i1 < first_max {
            i1 += 1;
            i3 = 0;
            i2 = 0;
        } else {
            break;
        }
    }
    out
}

/// `AABB.getCenter()` (`AABB`).
#[inline]
fn center(b: Aabb) -> Vec3 {
    Vec3::new(
        (b.min_x + b.max_x) * 0.5,
        (b.min_y + b.max_y) * 0.5,
        (b.min_z + b.max_z) * 0.5,
    )
}

/// `BlockPos.betweenClosed(AABB)` (`BlockPos`) —
/// floor(min)…floor(max), x/y/z-nested (`BlockPos`:
/// `x = index % width; slice = index / width; y = slice % height;
/// z = slice / height`).
pub fn between_closed(b: Aabb) -> Vec<BlockPos> {
    let min_x = floor_i(b.min_x);
    let min_y = floor_i(b.min_y);
    let min_z = floor_i(b.min_z);
    let max_x = floor_i(b.max_x);
    let max_y = floor_i(b.max_y);
    let max_z = floor_i(b.max_z);
    let mut out = Vec::new();
    for z in min_z..=max_z {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                out.push(BlockPos::new(x, y, z));
            }
        }
    }
    out
}

/// `addCollisionsAlongTravel` (`BlockGetter`): the
/// DDA along the box's furthest corner ray, clipping every cell
/// the corner ray passes and adding the corner-box cells the ray
/// segment through that cell crosses. Returns the iteration count,
/// or `None` when the visitor stopped early (`-1` in vanilla).
///
/// The visitor receives `(pos, iteration)`; returning `false` aborts
/// the whole traversal with `None`.
#[inline(never)]
fn add_collisions_along_travel(
    visited: &mut Vec<u64>,
    delta: Vec3,
    aabb_at_target: Aabb,
    visit: &mut dyn FnMut(BlockPos, i32) -> bool,
) -> Option<i32> {
    let (box_x, box_y, box_z) = (
        aabb_at_target.max_x - aabb_at_target.min_x,
        aabb_at_target.max_y - aabb_at_target.min_y,
        aabb_at_target.max_z - aabb_at_target.min_z,
    );
    // `getFurthestCorner(deltaMove)` (`BlockGetter`).
    let x_dot = delta.x.abs();
    let y_dot = delta.y.abs();
    let z_dot = delta.z.abs();
    let x_sign = if delta.x >= 0.0 { 1 } else { -1 };
    let y_sign = if delta.y >= 0.0 { 1 } else { -1 };
    let z_sign = if delta.z >= 0.0 { 1 } else { -1 };
    let (cx, cy, cz) = if x_dot <= y_dot && x_dot <= z_dot {
        (-x_sign, -z_sign, y_sign)
    } else if y_dot <= z_dot {
        (z_sign, -y_sign, -x_sign)
    } else {
        (-y_sign, x_sign, -z_sign)
    };

    let to_center = center(aabb_at_target);
    let to_corner = Vec3::new(
        to_center.x + box_x * 0.5 * cx as f64,
        to_center.y + box_y * 0.5 * cy as f64,
        to_center.z + box_z * 0.5 * cz as f64,
    );
    let from_corner = Vec3::new(to_corner.x - delta.x, to_corner.y - delta.y, to_corner.z - delta.z);
    let mut corner_x = floor_i(from_corner.x);
    let mut corner_y = floor_i(from_corner.y);
    let mut corner_z = floor_i(from_corner.z);

    let sign_x = sign(delta.x);
    let sign_y = sign(delta.y);
    let sign_z = sign(delta.z);
    let t_delta_x = if sign_x == 0 { f64::MAX } else { sign_x as f64 / delta.x };
    let t_delta_y = if sign_y == 0 { f64::MAX } else { sign_y as f64 / delta.y };
    let t_delta_z = if sign_z == 0 { f64::MAX } else { sign_z as f64 / delta.z };
    let mut t_x = t_delta_x * (if sign_x > 0 { 1.0 - frac(from_corner.x) } else { frac(from_corner.x) });
    let mut t_y = t_delta_y * (if sign_y > 0 { 1.0 - frac(from_corner.y) } else { frac(from_corner.y) });
    let mut t_z = t_delta_z * (if sign_z > 0 { 1.0 - frac(from_corner.z) } else { frac(from_corner.z) });

    let mut iterations = 0;
    while t_x <= 1.0 || t_y <= 1.0 || t_z <= 1.0 {
        if t_x < t_y {
            if t_x < t_z {
                corner_x += sign_x;
                t_x += t_delta_x;
            } else {
                corner_z += sign_z;
                t_z += t_delta_z;
            }
        } else if t_y < t_z {
            corner_y += sign_y;
            t_y += t_delta_y;
        } else {
            corner_z += sign_z;
            t_z += t_delta_z;
        }

        // `AABB.clip(corner cell, fromCorner, toCorner)` — the
        // slab ray-clip (`AabbExt::clip`).
        let cell = Aabb::new(
            corner_x as f64,
            corner_y as f64,
            corner_z as f64,
            (corner_x + 1) as f64,
            (corner_y + 1) as f64,
            (corner_z + 1) as f64,
        );
        if let Some((hit, _face)) = cell.clip(from_corner, to_corner) {
            iterations += 1;
            let hit_x = hit.x.clamp(corner_x as f64 + crate::STEP_EPS, corner_x as f64 + 1.0 - crate::STEP_EPS);
            let hit_y = hit.y.clamp(corner_y as f64 + crate::STEP_EPS, corner_y as f64 + 1.0 - crate::STEP_EPS);
            let hit_z = hit.z.clamp(corner_z as f64 + crate::STEP_EPS, corner_z as f64 + 1.0 - crate::STEP_EPS);
            let opp_x = floor_i(hit_x - box_x * cx as f64);
            let opp_y = floor_i(hit_y - box_y * cy as f64);
            let opp_z = floor_i(hit_z - box_z * cz as f64);
            for pos in between_corners_in_direction(
                (corner_x, corner_y, corner_z),
                (opp_x, opp_y, opp_z),
                delta,
            ) {
                let key = pos_key(pos);
                if !visited.contains(&key) {
                    visited.push(key);
                    if !visit(pos, iterations) {
                        return None;
                    }
                }
            }
        }
    }
    Some(iterations)
}

/// `BlockPos.asLong()` — the packed 64-bit key used by vanilla's
/// `LongOpenHashSet` dedup.
#[inline]
fn pos_key(p: BlockPos) -> u64 {
    ((p.x as u64 & 0x3FFFFFF) << 38) | ((p.z as u64 & 0x3FFFFFF) << 12) | (p.y as u64 & 0xFFF)
}

/// `BlockGetter.forEachBlockIntersectedBetween`
/// (`BlockGetter`): every block the `aabbAtTarget`
/// intersects while travelling `from → to`, in vanilla's visit
/// order. The visitor's `false` return aborts with `false`.
#[inline(always)]
pub fn for_each_block_intersected_between(
    from: Vec3,
    to: Vec3,
    aabb_at_target: Aabb,
    mut visit: impl FnMut(BlockPos, i32) -> bool,
) -> bool {
    for_each_block_intersected_between_dyn(from, to, aabb_at_target, &mut visit)
}

/// Non-generic core of [`for_each_block_intersected_between`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn for_each_block_intersected_between_dyn(
    from: Vec3,
    to: Vec3,
    aabb_at_target: Aabb,
    visit: &mut dyn FnMut(BlockPos, i32) -> bool,
) -> bool {
    let travel = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    if travel.x * travel.x + travel.y * travel.y + travel.z * travel.z < 1.0e-10 {
        // `Mth.square(1.0E-5F)`.
        for pos in between_closed(aabb_at_target) {
            if !visit(pos, 0) {
                return false;
            }
        }
        return true;
    }
    let mut visited: Vec<u64> = Vec::new();
    // `aabbAtTarget.move(travel.scale(-1.0))`.
    let back = Aabb::new(
        aabb_at_target.min_x - travel.x,
        aabb_at_target.min_y - travel.y,
        aabb_at_target.min_z - travel.z,
        aabb_at_target.max_x - travel.x,
        aabb_at_target.max_y - travel.y,
        aabb_at_target.max_z - travel.z,
    );
    let (f_x, f_y, f_z) = (floor_i(back.min_x), floor_i(back.min_y), floor_i(back.min_z));
    let (s_x, s_y, s_z) = (floor_i(back.max_x), floor_i(back.max_y), floor_i(back.max_z));
    for pos in between_corners_in_direction((f_x, f_y, f_z), (s_x, s_y, s_z), travel) {
        if !visit(pos, 0) {
            return false;
        }
        let key = pos_key(pos);
        if !visited.contains(&key) {
            visited.push(key);
        }
    }
    let iterations = match add_collisions_along_travel(&mut visited, travel, aabb_at_target, visit) {
        Some(n) => n,
        None => return false,
    };
    let (f_x, f_y, f_z) = (floor_i(aabb_at_target.min_x), floor_i(aabb_at_target.min_y), floor_i(aabb_at_target.min_z));
    let (s_x, s_y, s_z) = (floor_i(aabb_at_target.max_x), floor_i(aabb_at_target.max_y), floor_i(aabb_at_target.max_z));
    for pos in between_corners_in_direction((f_x, f_y, f_z), (s_x, s_y, s_z), travel) {
        let key = pos_key(pos);
        if !visited.contains(&key) {
            visited.push(key);
            if !visit(pos, iterations + 1) {
                return false;
            }
        }
    }
    true
}

/// `AABB.collidedAlongVector(vector, aabbs)` (`AABB`):
/// the box centre swept along `vector` clips any (inflated) shape
/// part.
pub fn collided_along_vector(b: Aabb, vector: Vec3, aabbs: &[Aabb]) -> bool {
    let from = center(b);
    let to = Vec3::new(from.x + vector.x, from.y + vector.y, from.z + vector.z);
    let (sx, sy, sz) = (
        b.max_x - b.min_x,
        b.max_y - b.min_y,
        b.max_z - b.min_z,
    );
    for part in aabbs {
        let inflated = Aabb::new(
            part.min_x - (sx * 0.5 - crate::STEP_EPS),
            part.min_y - (sy * 0.5 - crate::STEP_EPS),
            part.min_z - (sz * 0.5 - crate::STEP_EPS),
            part.max_x + (sx * 0.5 - crate::STEP_EPS),
            part.max_y + (sy * 0.5 - crate::STEP_EPS),
            part.max_z + (sz * 0.5 - crate::STEP_EPS),
        );
        if inflated.contains_point(to) || inflated.contains_point(from) {
            return true;
        }
        if inflated.clip(from, to).is_some() {
            return true;
        }
    }
    false
}

/// `Entity.collidedWithShapeMovingFrom(from, to, shape.toAabbs())`
/// (`Entity`).
pub fn collided_with_shape_moving_from(from: Vec3, to: Vec3, b: Aabb, aabbs: &[Aabb]) -> bool {
    let travel = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    collided_along_vector(b, travel, aabbs)
}

/// `Entity.collidedWithFluid(fluidState, pos, from, to)`
/// (`Entity` + `Fluid.getAABB` — the fluid's
/// `height`-tall box, `Fluid`). The port's
/// `fluid_height_at` is `FluidState.getHeight`
/// (`BlockGetter` default, `mc-physics`).
pub fn collided_with_fluid<G: BlockGetter + ?Sized>(
    getter: &G,
    pos: BlockPos,
    from: Vec3,
    to: Vec3,
    b: Aabb,
) -> bool {
    let height = getter.fluid_height_at(pos);
    if height <= 0.0 {
        return false;
    }
    let fluid = Aabb::new(
        pos.x as f64,
        pos.y as f64,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + height,
        pos.z as f64 + 1.0,
    );
    collided_with_shape_moving_from(from, to, b, &[fluid])
}
