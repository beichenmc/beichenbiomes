//! Entity pushing by moving pistons: the geometry and the movement limiter of
//! `PistonMovingBlockEntity` (26.3) and `PistonMath`, as pure functions.
//! The host (`LevelAccess::push_piston_entities`) gathers the entities, applies
//! their velocity and calls `Entity.move(PISTON)`; everything that decides *how
//! far* an entity is pushed lives here.
//!
//! - `moveCollidedEntities` (`PistonMovingBlockEntity`) → [`collided_delta`].
//! - `moveEntityByPiston` is the host's `Entity.move(PISTON)` with NOCLIP.
//! - `moveStuckEntities` → [`sticky_area`] for the honey block.
//! - `fixEntityWithinPistonBase` → [`fix_within_base`].
//! - `Entity.limitPistonMovement` (`Entity`) → [`PistonDeltas::limit`].

use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::blocks::dir;
use crate::piston_moving::MovingPiston;

/// `Mth.equal` 1e-5F cut-off of `Entity.limitPistonMovement` (`Entity`).
const PISTON_STEP_EPS: f64 = 9.999999747378752E-6;

/// `PistonMath.getMovementArea` (`PistonMath`): the slab the box sweeps
/// along `movement` by `amount`, one face of the box in that direction.
pub fn movement_area(aabb: &Aabb, movement: u8, amount: f64) -> Aabb {
    let (sx, sy, sz) = dir::step(movement);
    // `direction.getAxisDirection().getStep()` is the signed unit along the axis.
    let step = (sx + sy + sz) as f64;
    let delta = amount * step;
    let min = delta.min(0.0);
    let max = delta.max(0.0);
    match movement {
        dir::WEST => Aabb::new(aabb.min_x + min, aabb.min_y, aabb.min_z, aabb.min_x + max, aabb.max_y, aabb.max_z),
        dir::EAST => Aabb::new(aabb.max_x + min, aabb.min_y, aabb.min_z, aabb.max_x + max, aabb.max_y, aabb.max_z),
        dir::DOWN => Aabb::new(aabb.min_x, aabb.min_y + min, aabb.min_z, aabb.max_x, aabb.min_y + max, aabb.max_z),
        dir::NORTH => Aabb::new(aabb.min_x, aabb.min_y, aabb.min_z + min, aabb.max_x, aabb.max_y, aabb.min_z + max),
        dir::SOUTH => Aabb::new(aabb.min_x, aabb.min_y, aabb.max_z + min, aabb.max_x, aabb.max_y, aabb.max_z + max),
        // `UP` and the default branch (`PistonMath`).
        _ => Aabb::new(aabb.min_x, aabb.max_y + min, aabb.min_z, aabb.max_x, aabb.max_y + max, aabb.max_z),
    }
}

/// `AABB.minmax` (union of the two boxes' extents).
pub fn union(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(
        a.min_x.min(b.min_x),
        a.min_y.min(b.min_y),
        a.min_z.min(b.min_z),
        a.max_x.max(b.max_x),
        a.max_y.max(b.max_y),
        a.max_z.max(b.max_z),
    )
}

/// `PistonMovingBlockEntity.getMovement`: how far `aabb` must travel
/// along `movement` to get outside `outside`.
pub fn get_movement(outside: &Aabb, movement: u8, aabb: &Aabb) -> f64 {
    match movement {
        dir::EAST => outside.max_x - aabb.min_x,
        dir::WEST => aabb.max_x - outside.min_x,
        dir::DOWN => aabb.max_y - outside.min_y,
        dir::SOUTH => outside.max_z - aabb.min_z,
        dir::NORTH => aabb.max_z - outside.min_z,
        // `UP` and the default branch.
        _ => outside.max_y - aabb.min_y,
    }
}

/// `getExtendedProgress`: float, as in vanilla.
pub fn extended_progress(extending: bool, progress: f32) -> f32 {
    if extending { progress - 1.0 } else { 1.0 - progress }
}

/// `moveByPositionAndProgress`: `aabb` placed at the piston cell plus
/// the entity's current extension along its direction.
pub fn move_by_position_and_progress(pos: BlockPos, aabb: &Aabb, m: &MovingPiston) -> Aabb {
    let cur = extended_progress(m.extending, m.progress) as f64;
    let (sx, sy, sz) = dir::step(m.direction);
    aabb.moved(
        pos.x as f64 + cur * sx as f64,
        pos.y as f64 + cur * sy as f64,
        pos.z as f64 + cur * sz as f64,
    )
}

/// The moving block's shape bounds as the push sees them: the related state's
/// boxes (`getCollisionRelatedBlockState`) at the current extension.
pub fn related_boxes(pos: BlockPos, m: &MovingPiston) -> Vec<Aabb> {
    m.collision_related_state()
        .collision_shape()
        .iter()
        .map(|b| move_by_position_and_progress(pos, b, m))
        .collect()
}

/// `moveCollidedEntities` for one entity. `shape_boxes` are the related
/// boxes in block-local space (what `shape.toAabbs()` gives), `entity` the entity's
/// bounding box, `delta_progress` = `newProgress - progress`. Returns the distance
/// to move the entity along the piston's movement direction, or `None` when no move.
/// Slime-bounce, the push-reaction filter and the search slab are the host's.
pub fn collided_delta(
    pos: BlockPos,
    m: &MovingPiston,
    shape_boxes: &[Aabb],
    entity: &Aabb,
    delta_progress: f64,
) -> Option<f64> {
    let movement = m.movement_direction();
    let mut delta = 0.0_f64;
    for shape in shape_boxes {
        // .
        let moving = movement_area(&move_by_position_and_progress(pos, shape, m), movement, delta_progress);
        if moving.intersects(entity) {
            delta = delta.max(get_movement(&moving, movement, entity));
            if delta >= delta_progress {
                break;
            }
        }
    }
    // : `!(delta <= 0.0)`, then clamp and add the 0.01 push offset.
    if delta <= 0.0 || delta.is_nan() {
        return None;
    }
    Some(delta.min(delta_progress) + 0.01)
}

/// The search slab `getMovementArea(aabb, movement, deltaProgress).minmax(aabb)`
/// over `shape_boxes` (`aabb` = `shape.bounds()` moved).
pub fn search_area(pos: BlockPos, m: &MovingPiston, shape_boxes: &[Aabb], delta_progress: f64) -> Option<Aabb> {
    let mut it = shape_boxes.iter();
    let first = move_by_position_and_progress(pos, it.next()?, m);
    let bounds = it.fold(first, |acc, b| union(&acc, &move_by_position_and_progress(pos, b, m)));
    Some(union(&movement_area(&bounds, m.movement_direction(), delta_progress), &bounds))
}

/// `fixEntityWithinPistonBase`: an entity that a retracting source base
/// now overlaps is pushed back out of the base cell. Returns the distance along
/// `direction.opposite()` (the caller moves with `NOCLIP = direction`).
pub fn fix_within_base(pos: BlockPos, entity: &Aabb, direction: u8, delta_progress: f64) -> Option<f64> {
    let b = Aabb::UNIT.moved(pos.x as f64, pos.y as f64, pos.z as f64);
    if !entity.intersects(&b) {
        return None;
    }
    let opposite = dir::opposite(direction);
    let delta = get_movement(&b, opposite, entity) + 0.01;
    let inter = intersect(entity, &b);
    let delta_intersected = get_movement(&b, opposite, &inter) + 0.01;
    if (delta - delta_intersected).abs() < 0.01 {
        return Some(delta.min(delta_progress) + 0.01);
    }
    None
}

/// `AABB.intersect` (the common box of the two).
fn intersect(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(
        a.min_x.max(b.min_x),
        a.min_y.max(b.min_y),
        a.min_z.max(b.min_z),
        a.max_x.min(b.max_x),
        a.max_y.min(b.max_y),
        a.max_z.min(b.max_z),
    )
}

/// `moveStuckEntities` area for a honey block being moved horizontally:
/// `None` when the moved block is not honey or the movement is vertical.
pub fn sticky_area(pos: BlockPos, m: &MovingPiston) -> Option<Aabb> {
    if m.moved.block().name() != "minecraft:honey_block" {
        return None;
    }
    if !dir::is_horizontal(m.movement_direction()) {
        return None;
    }
    // `movedState.getCollisionShape(level, pos).max(Y)`; an empty shape reads 0.
    let sticky_top = m
        .moved
        .collision_shape()
        .iter()
        .map(|b| b.max_y)
        .fold(0.0_f64, f64::max);
    Some(move_by_position_and_progress(
        pos,
        &Aabb::new(0.0, sticky_top, 0.0, 1.0, 1.5000010000000001, 1.0),
        m,
    ))
}

/// `Entity.pistonDeltas` / `pistonDeltasGameTime` (`Entity`): how far each
/// axis has been pushed this game tick, capped at ±0.51.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PistonDeltas {
    pub game_time: i64,
    pub axes: [f64; 3],
}

impl PistonDeltas {
    /// `Entity.limitPistonMovement` (`Entity`) plus
    /// `applyPistonMovementRestriction`. Only the first non-zero axis
    /// survives; a move under `1e-5` after the cap is zero.
    pub fn limit(&mut self, game_time: i64, v: Vec3) -> Vec3 {
        if v.x * v.x + v.y * v.y + v.z * v.z <= 1.0E-7 {
            return v;
        }
        if game_time != self.game_time {
            self.axes = [0.0; 3];
            self.game_time = game_time;
        }
        if v.x != 0.0 {
            let xa = self.restrict(0, v.x);
            return if xa.abs() <= PISTON_STEP_EPS { Vec3::ZERO } else { Vec3::new(xa, 0.0, 0.0) };
        }
        if v.y != 0.0 {
            let ya = self.restrict(1, v.y);
            return if ya.abs() <= PISTON_STEP_EPS { Vec3::ZERO } else { Vec3::new(0.0, ya, 0.0) };
        }
        if v.z != 0.0 {
            let za = self.restrict(2, v.z);
            return if za.abs() <= PISTON_STEP_EPS { Vec3::ZERO } else { Vec3::new(0.0, 0.0, za) };
        }
        Vec3::ZERO
    }

    /// `applyPistonMovementRestriction` (`Entity`).
    fn restrict(&mut self, axis: usize, amount: f64) -> f64 {
        let min = (amount + self.axes[axis]).clamp(-0.51, 0.51);
        let allowed = min - self.axes[axis];
        self.axes[axis] = min;
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_at(x: f64, y: f64, z: f64) -> Aabb {
        Aabb::UNIT.moved(x, y, z)
    }

    /// `PistonMath.getMovementArea` (`PistonMath`): the sweep is the
    /// trailing face of the box, plus `amount` in the movement direction.
    #[test]
    fn movement_area_sweeps_the_leading_face() {
        let b = unit_at(0.0, 0.0, 0.0);
        let up = movement_area(&b, dir::UP, 0.5);
        assert_eq!((up.min_y, up.max_y), (1.0, 1.5));
        // `DOWN`: `delta = 0.5 * -1`, so the slab is `[minY - 0.5, minY]` (`PistonMath`).
        let down = movement_area(&b, dir::DOWN, 0.5);
        assert_eq!((down.min_y, down.max_y), (-0.5, 0.0));
        let east = movement_area(&b, dir::EAST, 0.25);
        assert_eq!((east.min_x, east.max_x), (1.0, 1.25));
        let north = movement_area(&b, dir::NORTH, 0.25);
        assert_eq!((north.min_z, north.max_z), (-0.25, 0.0));
    }

    /// `getMovement` for an extending UP movement: the entity must travel
    /// up until its bottom clears the top of the outside box.
    #[test]
    fn get_movement_measures_clearance() {
        let outside = unit_at(0.0, 0.0, 0.0);
        let ent = Aabb::new(0.2, 0.7, 0.2, 0.8, 1.7, 0.8);
        assert!((get_movement(&outside, dir::UP, &ent) - 0.3).abs() < 1e-12);
        assert!((get_movement(&outside, dir::DOWN, &ent) - 1.7).abs() < 1e-12);
    }

    /// `getExtendedProgress`: extending counts `progress - 1`, retracting `1 - progress`.
    #[test]
    fn extended_progress_is_signed_by_direction() {
        assert_eq!(extended_progress(true, 0.5), -0.5);
        assert_eq!(extended_progress(false, 0.5), 0.5);
    }

    /// `collided_delta` (`PistonMovingBlockEntity`): a standing player-sized
    /// box on a block being extended up by 0.5 is lifted by the half-step plus 0.01.
    #[test]
    fn extending_piston_lifts_a_box_resting_on_its_block() {
        let m = MovingPiston::new(block("minecraft:stone"), dir::UP, true, false);
        let shape = vec![Aabb::UNIT];
        // At progress 0 an extending block is drawn one cell below `pos` (`getExtendedProgress`
        // = -1), so the box it lifts sits on [-1, 0]; an entity standing on it has bottom 0.0.
        let ent = Aabb::new(0.2, 0.0, 0.2, 0.8, 1.8, 0.8);
        let d = collided_delta(BlockPos::new(0, 0, 0), &m, &shape, &ent, 0.5).expect("pushed");
        // The sweep [0, 0.5] reaches the entity bottom; getMovement = 0.5 - 0 = 0.5 = deltaProgress,
        // so the move is 0.5 + 0.01.
        assert!((d - 0.51).abs() < 1e-12, "got {d}");
    }

    /// A box clear of the moving block by more than the sweep is not pushed.
    #[test]
    fn entity_clear_of_the_sweep_is_not_pushed() {
        let m = MovingPiston::new(block("minecraft:stone"), dir::UP, true, false);
        let ent = Aabb::new(0.2, 5.0, 0.2, 0.8, 6.0, 0.8);
        assert_eq!(collided_delta(BlockPos::new(0, 0, 0), &m, &[Aabb::UNIT], &ent, 0.5), None);
    }

    /// `limitPistonMovement` (`Entity`): a per-tick budget of 0.51 per axis.
    #[test]
    fn limiter_caps_each_axis_per_game_tick() {
        let mut d = PistonDeltas::default();
        let first = d.limit(7, Vec3::new(0.0, 0.4, 0.0));
        assert!((first.y - 0.4).abs() < 1e-12);
        let second = d.limit(7, Vec3::new(0.0, 0.4, 0.0));
        assert!((second.y - 0.11).abs() < 1e-12, "budget left {}", second.y);
        let third = d.limit(7, Vec3::new(0.0, 0.4, 0.0));
        assert_eq!(third, Vec3::ZERO, "the axis is spent");
        // A new game tick resets the budget.
        let next = d.limit(8, Vec3::new(0.0, 0.4, 0.0));
        assert!((next.y - 0.4).abs() < 1e-12);
    }

    /// Only one axis survives the limiter: X wins over Y.
    #[test]
    fn limiter_keeps_only_the_first_axis() {
        let mut d = PistonDeltas::default();
        let v = d.limit(1, Vec3::new(0.3, 0.2, 0.0));
        assert_eq!(v, Vec3::new(0.3, 0.0, 0.0));
    }

    /// `moveStuckEntities`: honey moved sideways drags the sticky band;
    /// a non-honey or vertical movement has no band.
    #[test]
    fn sticky_band_only_for_horizontal_honey() {
        let honey = block("minecraft:honey_block");
        let m = MovingPiston::new(honey, dir::NORTH, true, false);
        let band = sticky_area(BlockPos::new(0, 0, 0), &m).expect("honey sideways");
        // `stickyTop` = honey's collision max Y (15/16) ; the band is [stickyTop, 1.500001].
        assert_eq!((band.min_y, band.max_y), (0.9375, 1.5000010000000001));
        let up = MovingPiston::new(honey, dir::UP, true, false);
        assert!(sticky_area(BlockPos::new(0, 0, 0), &up).is_none());
        let stone = MovingPiston::new(block("minecraft:stone"), dir::NORTH, true, false);
        assert!(sticky_area(BlockPos::new(0, 0, 0), &stone).is_none());
    }

    /// `fixEntityWithinPistonBase`: an entity poking into the base cell
    /// is pushed back out along the opposite direction.
    #[test]
    fn retracting_base_pushes_overlapping_entities_out() {
        let pos = BlockPos::new(0, 0, 0);
        // Top edge inside the base cell: `delta == deltaIntersected`, so it fires.
        let inside = Aabb::new(0.2, 0.1, 0.2, 0.8, 0.5, 0.8);
        let d = fix_within_base(pos, &inside, dir::UP, 0.5).expect("top inside the base");
        assert!((d - 0.51).abs() < 1e-12, "got {d}");
        // Poking through the top edge (`delta` far from `deltaIntersected`) does not fire.
        let through = Aabb::new(0.2, 0.5, 0.2, 0.8, 1.5, 0.8);
        assert!(fix_within_base(pos, &through, dir::UP, 0.5).is_none());
        let clear = Aabb::new(0.2, 2.0, 0.2, 0.8, 3.0, 0.8);
        assert!(fix_within_base(pos, &clear, dir::UP, 0.5).is_none());
    }

    fn block(name: &str) -> mc_data::block::BlockState {
        mc_data::block::Block::from_name(name).expect("registered").default_state()
    }
}
