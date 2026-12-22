//! `LivingEntity.updateFallFlyingMovement` (`LivingEntity`) —
//! the pure per-tick delta integration of an elytra glide, plus the
//! `travelFallFlying` collision damage computed from it
//! (`LivingEntity`).
//!
//! The step is deliberately separate from `step_living_with`: a gliding
//! entity never runs `LivingEntity.travel`'s air/fluid machinery — `travel`
//! dispatches to `travelFallFlying` before either (`LivingEntity`),
//! which applies this formula and then a plain `Entity.move` with NO gravity
//! tail and NO friction drag (`travelFallFlying` only calls `move` and
//! recomputes the horizontal collision damage). Every constant below is the
//! widened `float` vanilla stores (`0.9900000095367432` is `(double) 0.99F`).
//!
//! Cost: pure arithmetic over `Vec3` — no allocation, no world access.

use mc_data::math::Vec3;

/// `Mth.square((double) Math.cos(leanAngle))` as the `liftForce` term
/// (`LivingEntity`). Vanilla computes `Math.cos` on the
/// `float` lean angle widened to `double` (`Mth.square(double)`).
#[inline]
pub fn lift_force(lean_angle: f32) -> f64 {
    let c = libm::cos(f64::from(lean_angle));
    c * c
}

/// `Vec3.horizontalDistance()` = `sqrt(x² + z²)` (`Vec3`).
#[inline]
pub fn horizontal_distance(v: Vec3) -> f64 {
    libm::sqrt(v.x * v.x + v.z * v.z)
}

/// `LivingEntity.updateFallFlyingMovement(movement)`
/// (`LivingEntity`), verbatim:
///
/// ```text
/// leanAngle  = xRot * 0.017453292F          // the pitch, in radians
/// lookHorLen = sqrt(look.x² + look.z²)
/// moveHorLen = movement.horizontalDistance()
/// gravity    = getEffectiveGravity()
/// liftForce  = Mth.square(cos(leanAngle))
/// movement   = movement + (0, gravity * (-1 + liftForce * 0.75), 0)
/// if movement.y < 0 && lookHorLen > 0:
///     convert  = movement.y * -0.1 * liftForce
///     movement = movement + (look.x*convert/lookHorLen, convert, look.z*convert/lookHorLen)
/// if leanAngle < 0 && lookHorLen > 0:
///     convert  = moveHorLen * -sin(leanAngle) * 0.04
///     movement = movement + (-look.x*convert/lookHorLen, convert*3.2, -look.z*convert/lookHorLen)
/// if lookHorLen > 0:
///     movement = movement + ((look.x/lookHorLen * moveHorLen - movement.x) * 0.1, 0,
///                            (look.z/lookHorLen * moveHorLen - movement.z) * 0.1)
/// return movement * (0.9900000095367432, 0.9800000190734863, 0.9900000095367432)
/// ```
///
/// `look` is `Entity.getLookAngle()` (`calculateViewVector(xRot, yRot)`), and
/// `gravity` is `getEffectiveGravity()` — the caller resolves the
/// slow-falling cap, so this is the plain function of the four vanilla inputs.
pub fn update_fall_flying_movement(
    movement: Vec3,
    look: Vec3,
    x_rot: f32,
    gravity: f64,
) -> Vec3 {
    // `float leanAngle = this.getXRot() * 0.017453292F;`
    let lean_angle = x_rot * 0.017453292_f32;
    let look_hor_length = libm::sqrt(look.x * look.x + look.z * look.z);
    let move_hor_length = horizontal_distance(movement);
    let lift_force = lift_force(lean_angle);
    let mut m = Vec3::new(
        movement.x,
        movement.y + gravity * (-1.0 + lift_force * 0.75),
        movement.z,
    );
    if m.y < 0.0 && look_hor_length > 0.0 {
        let convert = m.y * -0.1 * lift_force;
        m = Vec3::new(
            m.x + look.x * convert / look_hor_length,
            m.y + convert,
            m.z + look.z * convert / look_hor_length,
        );
    }
    if f64::from(lean_angle) < 0.0 && look_hor_length > 0.0 {
        // `-Mth.sin(leanAngle)` (`LivingEntity`).
        let convert = move_hor_length * -f64::from(mc_rules::mth::sin(f64::from(lean_angle))) * 0.04;
        m = Vec3::new(
            m.x - look.x * convert / look_hor_length,
            m.y + convert * 3.2,
            m.z - look.z * convert / look_hor_length,
        );
    }
    if look_hor_length > 0.0 {
        m = Vec3::new(
            m.x + (look.x / look_hor_length * move_hor_length - m.x) * 0.1,
            m.y,
            m.z + (look.z / look_hor_length * move_hor_length - m.z) * 0.1,
        );
    }
    Vec3::new(
        m.x * 0.9900000095367432,
        m.y * 0.9800000190734863,
        m.z * 0.9900000095367432,
    )
}

/// `LivingEntity.handleFallFlyingCollisions(moveHorLength, newMoveHorLength)`
/// (`LivingEntity`): gliding into a wall damages the flyer by
/// `newSpeedDiff * 10 - 3` when that is positive.
///
/// `new_move_hor_length` is the post-`move` horizontal speed; vanilla only
/// runs this while `horizontalCollision` is set, which the caller checks.
#[inline]
pub fn fall_flying_collision_damage(move_hor_length: f64, new_move_hor_length: f64) -> f32 {
    // `float dmg = (float)(diff * 10.0 - 3.0);` — the difference is computed
    // in double, then widened to float exactly like Java.
    let diff = move_hor_length - new_move_hor_length;
    (diff * 10.0 - 3.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Vec3(0, -0.1, 0)` with a level look (`xRot 0`) and gravity `0.08`:
    /// the vertical step is `-0.1 + 0.08 * (-1 + 1 * 0.75)` = `-0.12`, then
    /// the `movement.y < 0` arm adds `-0.12 * -0.1 * 1 = 0.012`, giving
    /// `-0.108`, and the Y drag of `0.9800000190734863` lands `-0.10584...`.
    #[test]
    fn level_glide_applies_gravity_lift_and_drag() {
        let look = Vec3::new(0.0, 0.0, 1.0);
        let m = update_fall_flying_movement(Vec3::new(0.0, -0.1, 0.3), look, 0.0, 0.08);
        // gravity term
        let y1: f64 = -0.1 + 0.08 * (-1.0 + 0.75);
        assert!((y1 - -0.12).abs() < 1e-12);
        let convert = y1 * -0.1 * 1.0;
        let y2 = y1 + convert;
        assert!((y2 - -0.108).abs() < 1e-12);
        // The `movement.y < 0` arm also adds `convert` to Z here (look.z = 1,
        // lookHorLen = 1): 0.3 + 0.012 = 0.312. Then the `lookHorLen > 0` arm
        // pulls the horizontal 10 % back toward `look * moveHorLength` (0.3),
        // and the `0.99F` horizontal drag closes it.
        let z1 = 0.3 + 0.012;
        let z2 = z1 + (1.0 * 0.3 - z1) * 0.1;
        // x stays 0: look.x is 0 and the pull term targets `look.x * moveHor`.
        assert_eq!(m.x, 0.0);
        assert!((m.y - y2 * 0.9800000190734863).abs() < 1e-12);
        assert!((m.z - z2 * 0.9900000095367432).abs() < 1e-12);
    }

    /// A dive (`leanAngle < 0`) adds the `convert * 3.2` upward term:
    /// pitching down trades speed for altitude exactly like vanilla
    /// (`LivingEntity`).
    #[test]
    fn diving_adds_the_sine_term() {
        // xRot = -30° → leanAngle = -0.5235988 rad.
        let x_rot = -30.0_f32;
        let lean = x_rot * 0.017453292_f32;
        // A look vector with a horizontal component pointing +z.
        let look = Vec3::new(0.0, -0.5, 0.8660254037844387);
        let m = update_fall_flying_movement(Vec3::new(0.0, -0.2, 0.5), look, x_rot, 0.08);
        let move_hor = horizontal_distance(Vec3::new(0.0, -0.2, 0.5));
        let convert = move_hor * -f64::from(mc_rules::mth::sin(f64::from(lean))) * 0.04;
        // The sine term pushes Y up by convert * 3.2 unless the earlier arms
        // cancelled it, so a positive convert must show up in the result.
        assert!(convert > 0.0, "downward pitch gives a positive convert");
        assert!(m.y > -0.2 * 0.9800000190734863, "the dive term lifted y: {}", m.y);
    }

    /// `handleFallFlyingCollisions`: only a speed LOSS above `0.3` hurts, and
    /// the damage is `diff * 10 - 3`.
    #[test]
    fn wall_impact_damage_matches_vanilla() {
        assert_eq!(fall_flying_collision_damage(1.0, 1.0), -3.0);
        assert_eq!(fall_flying_collision_damage(1.0, 0.9), -2.0);
        assert!((fall_flying_collision_damage(1.0, 0.5) - 2.0).abs() < 1e-6);
        // A stopped glide at speed 1 deals 7.
        assert!((fall_flying_collision_damage(1.0, 0.0) - 7.0).abs() < 1e-6);
    }
}
