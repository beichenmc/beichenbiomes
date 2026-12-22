//! `Entity.restituteMovementAfterCollisions` (`Entity`, 26.3; the
//! 26.2 span was `808-855`), the per-entity bounce, with its helpers
//! `getBlockBounciness` (`Entity`), `getEntityBounciness`
//! (`Entity`, `LivingEntity` = the `bounciness` attribute), and the
//! `isSuppressingBounce` (`Entity` = `isShiftKeyDown`) and
//! `getAirDrag` (`Entity`, `LivingEntity`)
//! inputs. Runs at the end of `Entity.move` for collided moves
//! (`Entity`), before the caller's next-tick velocity.

use mc_data::math::Vec3;

/// `Mth.equal` (`Mth`): `Math.abs(f - g) < 1.0E-5`.
#[inline]
fn mth_equal(f: f64, g: f64) -> bool {
    (f - g).abs() < 1.0e-5
}

/// `Mth.lerp` (`Mth`): `start + delta * (end - start)`.
#[inline]
fn lerp(delta: f64, start: f64, end: f64) -> f64 {
    start + delta * (end - start)
}

/// The entity/world inputs `restituteMovementAfterCollisions` reads.
#[derive(Clone, Copy, Debug)]
pub struct BounceInput {
    /// `isSuppressingBounce()` (`Entity`): `isShiftKeyDown()`,
    /// the shared sneaking flag.
    pub suppressing_bounce: bool,
    /// `getEntityBounciness()` — the `bounciness` attribute for living
    /// entities (`LivingEntity`, `Attributes`, default
    /// `0.0`), `Entity`'s `0.0` otherwise (`Entity`).
    pub entity_bounciness: f64,
    /// `getEffectiveGravity()` (`Entity`): `getGravity()`.
    pub gravity: f64,
    /// `getAirDrag()` (`Entity`): `0.98` for non-omnidirectional
    /// movers (`LivingEntity` applies the modifier).
    pub air_drag: f64,
    /// `effectState.getBlock().getBounceRestitution()` (`Block`) of
    /// the `getOnPosLegacy()` block (`Entity`, `1052-1053`): `1.0` on
    /// slime blocks and `0.75` on beds (`Blocks`), `0.0`
    /// elsewhere.
    pub effect_block_restitution: f64,
    /// `this instanceof LivingEntity` factor of `getBlockBounciness`
    /// (`Entity`): non-living entities get `× 0.8`.
    pub is_living: bool,
    /// `effectState.is(BlockTags.SUPPRESSES_BOUNCE)` (`Entity`,
    /// `BlockTags`): the `suppresses_bounce` block tag.
    pub effect_block_suppresses: bool,
}

/// `Entity.getBlockBounciness` (`Entity`): `float blockBounciness = onBlock.getBounceRestitution();` then, for a
/// non-living entity, `blockBounciness *= 0.8F`. The product is float arithmetic, widened to `double` after, so `0.75F * 0.8F`
/// is not `0.75 * 0.8` in the last bits; the parity harness compares these bits.
pub fn block_bounciness(block_restitution: f32, is_living: bool) -> f64 {
    let mut bounciness = block_restitution;
    if !is_living {
        bounciness *= 0.8;
    }
    f64::from(bounciness)
}

/// Per-axis outcome of `Entity.move` as the bounce branch reads it
/// (`Entity`): `xCollision`/`zCollision` use `Mth.equal` on the
/// clipped-vs-input movement, `verticalCollision` is an exact `!=` and
/// `verticalCollisionBelow` additionally requires the clipped Y to be
/// negative.
#[derive(Clone, Copy, Debug)]
pub struct MoveCollisions {
    pub x_collision: bool,
    pub z_collision: bool,
    pub vertical_collision: bool,
    pub vertical_collision_below: bool,
}

impl MoveCollisions {
    /// The `Entity` flag computation from the move's input
    /// movement and the clipped movement `collide` returned. X/Z collisions
    /// use `Mth.equal` (1e-5), `verticalCollision` is the exact `!=`, and
    /// `verticalCollisionBelow` additionally requires the REQUESTED y —
    /// `delta.y < 0.0` (`Entity`), which a step-up can clip to a
    /// positive clipped y.
    pub fn from_move(movement: Vec3, clipped: Vec3) -> Self {
        Self {
            x_collision: !mth_equal(clipped.x, movement.x),
            z_collision: !mth_equal(clipped.z, movement.z),
            vertical_collision: clipped.y != movement.y,
            vertical_collision_below: clipped.y != movement.y && movement.y < 0.0,
        }
    }

    /// `Entity`'s gate: `movedVertically && verticalCollision ||
    /// horizontalCollision`, with `movedVertically = |delta.y| > 0` on the
    /// delta `move` was called with (`Entity`), NOT the clipped
    /// movement — a step-up that clipped `delta.y == 0` does not restitute.
    pub fn should_restitute(&self, requested_delta: Vec3) -> bool {
        (requested_delta.y.abs() > 0.0 && self.vertical_collision)
            || self.x_collision
            || self.z_collision
    }
}

/// `Entity.restituteMovementAfterCollisions` (`Entity`, 26.3).
///
/// `current` is `getDeltaMovement()` when `move` ran (the movement `move` was
/// called with), `movement` the same argument as passed to `move` — the y ratio
/// `movement.y / currentMovement.y` (`Entity`) therefore reads `1.0`
/// for a plain `move(SELF, getDeltaMovement())`; both are kept separate for
/// 1:1 fidelity. Returns `(movement_after_bounce, bounced)` — `bounced` drives
/// `gameEvent(GameEvent.BOUNCE)` and `syncPosition = true`
/// (`Entity`).
pub fn restitute_movement_after_collisions(
    inp: &BounceInput,
    current: Vec3,
    movement: Vec3,
    coll: MoveCollisions,
) -> (Vec3, bool) {
    // `double restitution = this.isSuppressingBounce() ? 0.0 : this.getEntityBounciness();`
    let mut restitution = if inp.suppressing_bounce {
        0.0
    } else {
        inp.entity_bounciness
    };
    let mut after = current;
    if coll.x_collision {
        after = Vec3::new(-current.x * restitution, after.y, after.z);
    }
    if coll.z_collision {
        after = Vec3::new(after.x, after.y, -current.z * restitution);
    }
    let mut bounced = restitution > 0.0 && (coll.x_collision || coll.z_collision);
    if coll.vertical_collision {
        if coll.vertical_collision_below {
            // `restitution = !(-currentMovement.y <= getEffectiveGravity()) && !isSuppressingBounce()`
            // `&& !effectState.is(SUPPRESSES_BOUNCE) ? max(restitution, block) : 0.0`
            // (`Entity`, 26.3; 26.2 had `<` at `Entity`).
            restitution = if !(-current.y <= inp.gravity)
                && !inp.suppressing_bounce
                && !inp.effect_block_suppresses
            {
                restitution.max(block_bounciness(inp.effect_block_restitution as f32, inp.is_living))
            } else {
                0.0
            };
        }
        let (gravity_compensation, effective_drag) = if restitution > 0.0 {
            // `portionWithMovement = movement.y / currentMovement.y`,
            // `gravityCompensation = portion * gravity`,
            // `effectiveDrag = Mth.lerp(portion, 1.0, getAirDrag())`
            // (`Entity`).
            let portion = movement.y / current.y;
            (portion * inp.gravity, lerp(portion, 1.0, inp.air_drag))
        } else {
            (0.0, 1.0)
        };
        if restitution > 0.0 {
            bounced = true;
        }
        after = Vec3::new(
            after.x,
            (gravity_compensation - current.y) * effective_drag * restitution,
            after.z,
        );
    }
    (after, bounced)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BounceInput {
        BounceInput {
            suppressing_bounce: false,
            entity_bounciness: 0.0,
            gravity: 0.08,
            air_drag: 0.98,
            effect_block_restitution: 0.0,
            is_living: true,
            effect_block_suppresses: false,
        }
    }

    const FALL: Vec3 = Vec3::new(0.5, -0.5, 0.0);

    #[test]
    fn a_landing_at_exactly_the_gravity_speed_does_not_bounce() {
        // 26.3 `Entity`: `!(-currentMovement.y <= getEffectiveGravity())` gates the
        // bounce, so `-vy == gravity` no longer bounces (26.2's `<` did).
        let mut inp = base();
        inp.entity_bounciness = 1.0;
        let coll = MoveCollisions {
            x_collision: false,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let at_gravity = Vec3::new(0.0, -0.08, 0.0);
        let (_, bounced) = restitute_movement_after_collisions(&inp, at_gravity, at_gravity, coll);
        assert!(!bounced);
        let just_above = Vec3::new(0.0, -0.09, 0.0);
        let (after, bounced) = restitute_movement_after_collisions(&inp, just_above, just_above, coll);
        assert!(bounced);
        assert!(after.y > 0.0);
    }

    #[test]
    fn entity_bounciness_flips_horizontal_velocity_on_wall_hit() {
        // `Entity`: X inverts scaled by the restitution.
        let mut inp = base();
        inp.entity_bounciness = 1.0;
        let coll = MoveCollisions {
            x_collision: true,
            z_collision: false,
            vertical_collision: false,
            vertical_collision_below: false,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, FALL, FALL, coll);
        assert_eq!(after, Vec3::new(-0.5, -0.5, 0.0));
        assert!(bounced);
    }

    #[test]
    fn suppressing_bounce_kills_all_restitution() {
        // `isSuppressingBounce()` forces restitution 0 (`Entity`).
        let mut inp = base();
        inp.entity_bounciness = 1.0;
        inp.suppressing_bounce = true;
        let coll = MoveCollisions {
            x_collision: true,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, FALL, FALL, coll);
        // With restitution 0 the collided axes are zeroed: X becomes
        // `-current.x * 0` and Y `(gravityCompensation - vy) * drag * 0`
        // (`Entity`) — the branch replaces vanilla's
        // plain collision stop.
        assert_eq!(after, Vec3::new(-0.0, 0.0, 0.0));
        assert!(!bounced);
    }

    #[test]
    fn slime_floor_bounces_any_entity() {
        // Slime `bounceRestitution(1.0F)` (`Blocks`): even with
        // `bounciness` 0, `max(restitution, blockBounciness)` gives 1.0
        // (`Entity`) and the Y branch rescales.
        let mut inp = base();
        inp.effect_block_restitution = 1.0;
        let coll = MoveCollisions {
            x_collision: false,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, FALL, FALL, coll);
        // (gravity - vy) * air_drag * restitution = (0.08 + 0.5) * 0.98 * 1.0.
        assert!((after.y - 0.58 * 0.98).abs() < 1e-12);
        assert_eq!(after.x, FALL.x);
        assert!(bounced);
    }

    #[test]
    fn slow_downward_move_does_not_bounce() {
        // `!(-vy < gravity)` guard (`Entity`): |vy| below gravity
        // zeroes the restitution.
        let mut inp = base();
        inp.effect_block_restitution = 1.0;
        let slow = Vec3::new(0.0, -0.05, 0.0);
        let coll = MoveCollisions {
            x_collision: false,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, slow, slow, coll);
        assert_eq!(after.y, 0.0);
        assert!(!bounced);
    }

    #[test]
    fn suppressing_block_kills_floor_bounce() {
        // `effectState.is(BlockTags.SUPPRESSES_BOUNCE)` (`Entity`).
        let mut inp = base();
        inp.effect_block_restitution = 1.0;
        inp.effect_block_suppresses = true;
        let coll = MoveCollisions {
            x_collision: false,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, FALL, FALL, coll);
        assert_eq!(after.y, 0.0);
        assert!(!bounced);
    }

    #[test]
    fn non_living_entities_scale_block_bounciness_by_0_8() {
        // `getBlockBounciness` (`Entity`).
        let mut inp = base();
        inp.effect_block_restitution = 1.0;
        inp.is_living = false;
        let coll = MoveCollisions {
            x_collision: false,
            z_collision: false,
            vertical_collision: true,
            vertical_collision_below: true,
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, FALL, FALL, coll);
        // `blockBounciness *= 0.8F` is float (Entity): 1.0F * 0.8F is the f32 0.8, not the f64 one.
        assert!((after.y - 0.58 * 0.98 * f64::from(1.0_f32 * 0.8_f32)).abs() < 1e-12);
        assert!(bounced);
    }

    #[test]
    fn move_collisions_follow_entity_java_765_771() {
        let movement = Vec3::new(1.0, -1.0, 0.0);
        let clipped = Vec3::new(0.0, -1.0, 0.0);
        let coll = MoveCollisions::from_move(movement, clipped);
        assert!(coll.x_collision);
        assert!(!coll.z_collision);
        // clipped.y == movement.y -> no vertical collision, but the gate still
        // fires on the horizontal collision (`Entity`).
        assert!(!coll.vertical_collision);
        assert!(!coll.vertical_collision_below);
        assert!(coll.should_restitute(movement));
        // `movedVertically` reads the delta `move` was called with
        // (`Entity`), not the clipped result: a step-up that adds
        // clipped.y while delta.y stays 0 does not restitute.
        // The step-up keeps x (no horizontal collision) and adds clipped.y while the requested delta.y stays 0.
        let step_up = MoveCollisions::from_move(Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 0.5, 0.0));
        assert!(step_up.vertical_collision);
        assert!(!step_up.x_collision && !step_up.z_collision);
        assert!(!step_up.should_restitute(Vec3::new(1.0, 0.0, 0.0)));
    }
}
