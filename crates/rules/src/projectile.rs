//! Projectile launch + hit mechanics — `world/entity/projectile/*` and
//! `world/item/{Bow,Crossbow,Trident,Enderpearl,WindCharge,Snowball,Egg}Item`
//! for vanilla 26.1.2.
//!
//! Deterministic: every RNG call is taken from a `rand::Rng` the caller owns
//! (server uses the `LegacyRandomSource`/`Xoroshiro` port in `mc-random`).

use crate::effects::DamageType;
use mc_data::math::Vec3;
use crate::mth;

// ---------------------------------------------------------------------------
// `Projectile` — launch math (`world/entity/projectile/Projectile`)
// ---------------------------------------------------------------------------

/// `0.017453292` = PI/180 (`Projectile.shootFromRotation`, `Projectile`).
pub const DEG_TO_RAD: f32 = 0.017453292;
/// `180/PI` used to recover the entity rotation from the shot vector
/// (`Projectile`).
pub const RAD_TO_DEG: f64 = 57.2957763671875;
/// Spread per `uncertainty` unit — `RandomSource.triangle(0, 0.0172275*unc)`
/// (`Projectile`).
pub const SPREAD_PER_UNCERTAINTY: f64 = 0.0172275;

/// `Vec3.isFinite()` (`Vec3`): all three components finite.
///
/// Used by `Projectile` #2's non-finite shooter-movement guard.
#[inline]
pub fn vec_is_finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// `RandomSource.triangle(mean, spread)` (`util/RandomSource`):
/// `mean + spread*(nextDouble - nextDouble)` — a symmetric triangular
/// distribution in `±spread`.
#[inline]
pub fn triangle<R: rand::Rng>(random: &mut R, mean: f64, spread: f64) -> f64 {
    mean + spread * (random.random::<f64>() - random.random::<f64>())
}

/// `Projectile.getMovementToShoot` (`Projectile`) — normalize the
/// direction, add 3 triangle draws, scale by `power`.
pub fn movement_to_shoot<R: rand::Rng>(
    dir: Vec3,
    power: f32,
    uncertainty: f32,
    random: &mut R,
) -> Vec3 {
    let n = dir.normalize();
    let s = SPREAD_PER_UNCERTAINTY * uncertainty as f64;
    Vec3::new(
        n.x + triangle(random, 0.0, s),
        n.y + triangle(random, 0.0, s),
        n.z + triangle(random, 0.0, s),
    )
    .scale(power as f64)
}

/// `Projectile.shoot` (`Projectile`) — direction + power + spread.
/// Returns the delta movement the projectile takes.
#[inline]
pub fn shoot<R: rand::Rng>(
    dir: Vec3,
    power: f32,
    uncertainty: f32,
    random: &mut R,
) -> Vec3 {
    movement_to_shoot(dir, power, uncertainty, random)
}

/// `Projectile.shootFromRotation` (`Projectile`) — 26.1 keeps the
/// shooter-velocity inheritance: delta += `(src_vx, src_vy if !onGround else 0,
/// src_vz)`.
///
/// Paper patch `Projectile` #2 (config
/// `misc.disable-relative-projectile-velocity`): a non-finite shooter movement
/// is replaced with `Vec3.ZERO` first, and the inheritance is skipped entirely
/// when `disable_relative_velocity` is set. The caller passes `true` only when
/// the knob is on (`knobs.base != Vanilla`).
///
/// Returns `(delta_movement, yaw_deg, pitch_deg)`.
#[allow(clippy::too_many_arguments)]
pub fn shoot_from_rotation<R: rand::Rng>(
    x_rot: f32,
    y_rot: f32,
    y_offset: f32,
    power: f32,
    uncertainty: f32,
    shooter_movement: Vec3,
    shooter_on_ground: bool,
    disable_relative_velocity: bool,
    random: &mut R,
) -> (Vec3, f32, f32) {
    // Look vector: `Mth.sin`/`Mth.cos` of the rotation in radians, the `* 0.017453292F` factor converting degrees first
    // (`Projectile`). The float overloads (`sin_f32`/`cos_f32`) — widening into the truncating double
    // overloads diverges from the 26.4 oracle on most launches.
    let xd = -crate::mth::sin_f32(y_rot * DEG_TO_RAD) * crate::mth::cos_f32(x_rot * DEG_TO_RAD);
    let yd = -crate::mth::sin_f32((x_rot + y_offset) * DEG_TO_RAD);
    let zd = crate::mth::cos_f32(y_rot * DEG_TO_RAD) * crate::mth::cos_f32(x_rot * DEG_TO_RAD);
    let movement = shoot(Vec3::new(xd as f64, yd as f64, zd as f64), power, uncertainty, random);
    // Paper `Projectile` #2: `if (!sourceMovement.isFinite())
    // sourceMovement = Vec3.ZERO;`.
    let shooter_movement = if vec_is_finite(shooter_movement) {
        shooter_movement
    } else {
        Vec3::ZERO
    };
    // Shooter velocity inheritance — only when airborne does the vertical
    // component carry over (26.1: `source.onGround() ? 0.0 : vy`), and Paper's
    // `disable-relative-projectile-velocity` drops it entirely.
    let delta = if disable_relative_velocity {
        movement
    } else {
        Vec3::new(
            movement.x + shooter_movement.x,
            movement.y + if shooter_on_ground { 0.0 } else { shooter_movement.y },
            movement.z + shooter_movement.z,
        )
    };
    // `Projectile.shoot` sets the rotation from the PRE-momentum movement (`Projectile` runs before
    // `shootFromRotation` adds the shooter's momentum).
    let (yaw, pitch) = shot_rotation(movement);
    (delta, yaw, pitch)
}

/// `Projectile.shoot`'s stored rotation (`Projectile`): yaw = `Mth.atan2(x, z)` and pitch =
/// `Mth.atan2(y, horizontal distance)`, in degrees.
pub fn shot_rotation(movement: Vec3) -> (f32, f32) {
    let horiz = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let yaw = (crate::mth::atan2(movement.x, movement.z) * RAD_TO_DEG) as f32;
    let pitch = (crate::mth::atan2(movement.y, horiz) * RAD_TO_DEG) as f32;
    (yaw, pitch)
}

/// `Entity.calculateViewVector` (`Entity`): the look direction of a rotation pair, through `Mth`.
pub fn calculate_view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let real_x_rot = x_rot * DEG_TO_RAD;
    let real_y_rot = -y_rot * DEG_TO_RAD;
    // The float overloads, as in `shoot_from_rotation` (see `crate::mth::sin_f32`).
    let y_cos = crate::mth::cos_f32(real_y_rot);
    let y_sin = crate::mth::sin_f32(real_y_rot);
    let x_cos = crate::mth::cos_f32(real_x_rot);
    let x_sin = crate::mth::sin_f32(real_x_rot);
    Vec3::new((y_sin * x_cos) as f64, (-x_sin) as f64, (y_cos * x_cos) as f64)
}

/// `Entity.calculateUpVector` (`Entity`): the view vector of the pitch lowered by 90 degrees.
pub fn calculate_up_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    calculate_view_vector(x_rot - 90.0, y_rot)
}

/// `CrossbowItem.shootProjectile`, the non-target branch (`CrossbowItem`): the view vector turned by
/// `angle` degrees about the up vector (JOML's axis-angle rotation), before `Projectile.shoot`, which adds no momentum.
pub fn crossbow_shot_vector(x_rot: f32, y_rot: f32, angle: f32) -> Vec3 {
    let up = calculate_up_vector(x_rot, y_rot);
    let turn = Quaternion::set_angle_axis((angle * DEG_TO_RAD) as f64, up.x, up.y, up.z);
    let view = calculate_view_vector(x_rot, y_rot);
    let (x, y, z) = turn.transform(view.x as f32, view.y as f32, view.z as f32);
    Vec3::new(x as f64, y as f64, z as f64)
}

/// JOML 1.10.9's `Quaternionf`, the version vanilla 26.3 links: the double `setAngleAxis` and `Vector3f.rotate`
/// (`transform`), with float fields. On the pinned JVM JOML's `Runtime.HAS_Math_fma` is false, so its `Math.fma` is the
/// plain `a * b + c` (`org.joml.Math.fma`, fallback branch): the sums below round each product first.
struct Quaternion {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

impl Quaternion {
    /// `Quaternionf.setAngleAxis(double, double, double, double)`: the axis scaled by `sin(angle / 2)`, `w` from
    /// `Math.cosFromSin`.
    fn set_angle_axis(angle: f64, x: f64, y: f64, z: f64) -> Self {
        let s = libm::sin(angle * 0.5);
        Self { x: (x * s) as f32, y: (y * s) as f32, z: (z * s) as f32, w: cos_from_sin(s, angle * 0.5) as f32 }
    }

    /// `Quaternionf.transform(float, float, float, Vector3f)`: the rotation matrix rows, each a sum of products.
    fn transform(&self, vx: f32, vy: f32, vz: f32) -> (f32, f32, f32) {
        let (x, y, z, w) = (self.x, self.y, self.z, self.w);
        let (x2, y2, z2, w2) = (x * x, y * y, z * z, w * w);
        let (xy, xz, yz) = (x * y, x * z, y * z);
        let (xw, yw, zw) = (x * w, y * w, z * w);
        let s = 1.0 / (x2 + y2 + z2 + w2);
        let rx = (x2 - y2 - z2 + w2) * s * vx + (2.0 * (xy - zw) * s * vy + (2.0 * (xz + yw) * s) * vz);
        let ry = 2.0 * (xy + zw) * s * vx + ((y2 - x2 - z2 + w2) * s * vy + (2.0 * (yz - xw) * s) * vz);
        let rz = 2.0 * (xz - yw) * s * vx + (2.0 * (yz + xw) * s * vy + ((z2 - x2 - y2 + w2) * s) * vz);
        (rx, ry, rz)
    }
}

/// `Math.cosFromSin(double, double)` in JOML (fast math off): `cos` of the angle from its sine, negated past pi.
fn cos_from_sin(s: f64, angle: f64) -> f64 {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    let cos = (1.0 - s * s).sqrt();
    let t = angle + FRAC_PI_2;
    let mut a = t - ((t / TAU) as i32) as f64 * TAU;
    if a < 0.0 {
        a += TAU;
    }
    if a >= PI { -cos } else { cos }
}

/// `ProjectileWeaponItem.shoot`'s fan (`ProjectileWeaponItem` and the loop): the angle, in
/// degrees, of each of `count` projectiles spread over `max_angle` (the multishot spread).
pub fn multishot_angles(count: usize, max_angle: f32) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let step = if count == 1 { 0.0 } else { 2.0 * max_angle / (count - 1) as f32 };
    let offset = ((count - 1) % 2) as f32 * step / 2.0;
    let mut direction = 1.0_f32;
    (0..count)
        .map(|i| {
            let angle = offset + direction * (((i + 1) / 2) as f32) * step;
            direction = -direction;
            angle
        })
        .collect()
}

/// The riptide launch velocity (`TridentItem`): the look direction scaled to the riptide strength. The
/// caller pushes it onto the player (`Entity.push`).
pub fn riptide_push(x_rot: f32, y_rot: f32, strength: f32) -> Vec3 {
    let mut xd = -crate::mth::sin_f32(y_rot * DEG_TO_RAD) * crate::mth::cos_f32(x_rot * DEG_TO_RAD);
    let mut yd = -crate::mth::sin_f32(x_rot * DEG_TO_RAD);
    let mut zd = crate::mth::cos_f32(y_rot * DEG_TO_RAD) * crate::mth::cos_f32(x_rot * DEG_TO_RAD);
    let dist = (xd * xd + yd * yd + zd * zd).sqrt();
    xd *= strength / dist;
    yd *= strength / dist;
    zd *= strength / dist;
    Vec3::new(xd as f64, yd as f64, zd as f64)
}

/// `Projectile.lerpRotation` (`Projectile`): wrap the target into `[rot_o - 180, rot_o + 180)`, then
/// `Mth.lerp(0.2F, rot_o, rot)` (`Mth`: `start + delta * (end - start)`, in float).
pub fn lerp_rotation(rot_o: f32, rot: f32) -> f32 {
    let mut rot_o = rot_o;
    while rot - rot_o < -180.0 {
        rot_o -= 360.0;
    }
    while rot - rot_o >= 180.0 {
        rot_o += 360.0;
    }
    rot_o + 0.2 * (rot - rot_o)
}

/// The facing a flight tick gives a projectile: an arrow's `AbstractArrow.tick` (`AbstractArrow`, from the
/// tick-start movement, before the move) or a throwable's `Projectile.updateRotation` (`Projectile`, from
/// the movement after the step). Each stored rotation lerps 20% toward its `Mth.atan2` target (`Mth`); a zero
/// movement faces 0 (`atan2(0, 0) = 0`).
pub fn facing(x_rot: f32, y_rot: f32, movement: Vec3) -> (f32, f32) {
    let horizontal = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let y_target = (mth::atan2(movement.x, movement.z) * RAD_TO_DEG) as f32;
    let x_target = (mth::atan2(movement.y, horizontal) * RAD_TO_DEG) as f32;
    (lerp_rotation(x_rot, x_target), lerp_rotation(y_rot, y_target))
}

// ---------------------------------------------------------------------------
// Entity-stream effect draws (`Entity.random`)
// ---------------------------------------------------------------------------

/// The draw surface the projectile hit/fluid effects run off an entity's own
/// `Entity.random` stream. One trait so the live server (`GameRng`) and the
/// parity probe (`LegacyRandomSource`, the stream vanilla's
/// `RandomSource.create(seed)` gives the oracle) run the *same* draw
/// sequences through the functions below: the draws are unconditional game
/// logic, taken whether or not a draw trace is recording.
pub trait ProjectileRandom {
    /// `RandomSource.nextFloat`.
    fn next_float(&mut self) -> f32;
    /// `RandomSource.nextDouble`.
    fn next_double(&mut self) -> f64;
    /// Paired X/Z portal particle velocities.
    fn gaussian_pair(&mut self) -> (f64, f64);
    /// `RandomSource.nextInt(bound)`.
    fn next_int_bound(&mut self, bound: i32) -> i32;
}

impl ProjectileRandom for mc_random::LegacyRandomSource {
    #[inline]
    fn next_float(&mut self) -> f32 {
        mc_random::LegacyRandomSource::next_float(self)
    }
    #[inline]
    fn next_double(&mut self) -> f64 {
        mc_random::LegacyRandomSource::next_double(self)
    }
    #[inline]
    fn gaussian_pair(&mut self) -> (f64, f64) {
        (self.next_gaussian(), self.next_gaussian())
    }
    #[inline]
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::LegacyRandomSource::next_int_bound(self, bound)
    }
}

impl ProjectileRandom for mc_random::GameRng {
    #[inline]
    fn next_float(&mut self) -> f32 {
        self.next_f32()
    }
    #[inline]
    fn next_double(&mut self) -> f64 {
        self.next_f64()
    }
    fn gaussian_pair(&mut self) -> (f64, f64) {
        // GameRng has no Gaussian cache. Consume both polar samples together.
        loop {
            let x = 2.0 * self.next_f64() - 1.0;
            let y = 2.0 * self.next_f64() - 1.0;
            let s = x * x + y * y;
            if s > 0.0 && s < 1.0 {
                let scale = (-2.0 * s.ln() / s).sqrt();
                return (x * scale, y * scale);
            }
        }
    }
    #[inline]
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.next_int(bound)
    }
}

/// `AbstractArrow`'s hit sound pitch (`AbstractArrow.onHitEntity` and the
/// hit-ground sound of `onHitBlock`): `1.2F / (nextFloat * 0.2F + 0.9F)`, one
/// `nextFloat` on the arrow's own stream.
#[inline]
pub fn arrow_hit_ground_pitch<R: ProjectileRandom>(rng: &mut R) -> f32 {
    1.2f32 / (rng.next_float() * 0.2f32 + 0.9f32)
}

/// `ProjectileDeflection.REVERSE`'s turn (`ProjectileDeflection`): `170F +
/// nextFloat * 20F` degrees, one `nextFloat` on the projectile's own stream.
#[inline]
pub fn arrow_deflect_turn<R: ProjectileRandom>(rng: &mut R) -> f32 {
    170.0f32 + rng.next_float() * 20.0f32
}

/// `Entity.playEntityOnFireExtinguishedSound`'s pitch (`Entity`):
/// `1.6 + (nextFloat - nextFloat) * 0.4`, two `nextFloat` draws.
#[inline]
pub fn extinguish_pitch<R: ProjectileRandom>(rng: &mut R) -> f32 {
    1.6 + (rng.next_float() - rng.next_float()) * 0.4
}

/// The water-splash sound pitch (`Entity.doWaterSplashEffect` via the swim
/// splash sound): `1 + (nextFloat - nextFloat) * 0.4`, two `nextFloat` draws.
#[inline]
pub fn splash_pitch<R: ProjectileRandom>(rng: &mut R) -> f32 {
    1.0 + (rng.next_float() - rng.next_float()) * 0.4
}

/// `Entity.doWaterSplashEffect`'s draws on a water entry (the tick the fluid
/// interaction first finds the box in water): the splash pitch's two floats,
/// then the bubble particles' five doubles per particle. `half_width` is the
/// entity's half bounding-box width; the particle count is
/// `ceil(1 + half_width * 40)`. Reduce the two clouds to packet spreads:
/// the client samples each particle from one burst per effect.
pub fn water_entry_splash<R: ProjectileRandom>(rng: &mut R, half_width: f64) -> (f32, usize, Vec3, Vec3) {
    let pitch = splash_pitch(rng);
    let particles = (1.0 + half_width * 40.0).ceil() as usize;
    let mut bubbles = Vec3::ZERO;
    let mut splash = Vec3::ZERO;
    let offset = |r: &mut R| (r.next_double() * 2.0 - 1.0) * half_width * 2.0;
    for _ in 0..particles {
        let x = offset(rng);
        let z = offset(rng);
        let y = rng.next_double() * 0.2;
        bubbles.x += x * x;
        bubbles.y += y * y;
        bubbles.z += z * z;
    }
    for _ in 0..particles {
        let x = offset(rng);
        let z = offset(rng);
        splash.x += x * x;
        splash.z += z * z;
    }
    let spread = |v: Vec3| {
        let n = particles as f64;
        Vec3::new((v.x / n).sqrt(), (v.y / n).sqrt(), (v.z / n).sqrt())
    };
    (pitch, particles, spread(bubbles), spread(splash))
}

/// `ThrownEgg.onHit`'s hatch (`ThrownEgg`): `nextInt(8) == 0` hatches one
/// chicken, and only then does `nextInt(32) == 0` make it four. Returns the
/// chick count (0, 1 or 4).
pub fn egg_hatch_count<R: ProjectileRandom>(rng: &mut R) -> u32 {
    if rng.next_int_bound(8) != 0 {
        return 0;
    }
    if rng.next_int_bound(32) == 0 { 4 } else { 1 }
}

/// `ThrownEnderpearl.onHit`'s portal particles (`ThrownEnderpearl`): 32
/// particles, each drawing one `nextDouble` (the y offset roll) then two
/// `nextGaussian` (the x/z velocity rolls) on the pearl's own stream.
/// Returns the raw `(double, gaussian, gaussian)` triples in draw order.
pub fn pearl_portal_particle_draws<R: ProjectileRandom>(rng: &mut R) -> [(f64, f64, f64); 32] {
    let mut draws = [(0.0, 0.0, 0.0); 32];
    for draw in &mut draws {
        let y = rng.next_double();
        let (x, z) = rng.gaussian_pair();
        *draw = (y, x, z);
    }
    draws
}

// ---------------------------------------------------------------------------
// Per-projectile flight physics
// ---------------------------------------------------------------------------

/// Flight integrator constants — gravity per tick and drag multipliers.
/// Sources: `AbstractArrow` (water inertia 0.6),
/// `ThrowableProjectile`, `ThrownTrident`,
/// `AbstractHurtingProjectile` (no gravity, inertia 1.0).
#[derive(Clone, Copy, Debug)]
pub struct ProjectilePhysics {
    /// `getDefaultGravity` — acceleration subtracted from `vy` each tick.
    pub gravity: f64,
    /// Air drag (`inertia`).
    pub air_drag: f32,
    /// Water drag (`liquid inertia`).
    pub water_drag: f32,
    /// Launch power.
    pub power: f32,
    /// `uncertainty` for the launch spread.
    pub uncertainty: f32,
    /// Y-rotation offset in degrees (`shootFromRotation` `yOffset`).
    pub y_offset: f32,
}

/// `AbstractArrow`/`ThrowableItemProjectile` physics, per projectile kind.
pub const ARROW_PHYSICS: ProjectilePhysics = ProjectilePhysics {
    gravity: 0.05,
    air_drag: 0.99,
    water_drag: 0.6,
    power: 3.0, // bow full draw
    uncertainty: 1.0,
    y_offset: 0.0,
};
/// `ThrownTrident` — same as arrow (ThrownTrident).
pub const TRIDENT_PHYSICS: ProjectilePhysics = ProjectilePhysics {
    gravity: 0.05,
    air_drag: 0.99,
    water_drag: 0.99,
    power: 2.5,
    uncertainty: 1.0,
    y_offset: 0.0,
};
/// `ThrowableItemProjectile` — snowball/egg/enderpearl/splash
/// (`ThrowableProjectile`).
pub const THROWABLE_PHYSICS: ProjectilePhysics = ProjectilePhysics {
    gravity: 0.03,
    air_drag: 0.99,
    water_drag: 0.8,
    power: 1.5,
    uncertainty: 1.0,
    y_offset: 0.0,
};
/// Splash/lingering potions — same base physics but thrown with power 0.5 and
/// `-20°` offset (`ThrowablePotionItem`).
pub const POTION_PHYSICS: ProjectilePhysics = ProjectilePhysics {
    gravity: 0.05,
    air_drag: 0.99,
    water_drag: 0.8,
    power: 0.5,
    uncertainty: 1.0,
    y_offset: -20.0,
};
/// Player-thrown `WindCharge` — no gravity, no drag
/// (`AbstractWindCharge:accelerationPower=0.0`, `getInertia=1.0`).
pub const WIND_CHARGE_PHYSICS: ProjectilePhysics = ProjectilePhysics {
    gravity: 0.0,
    air_drag: 1.0,
    water_drag: 1.0,
    power: 1.5,
    uncertainty: 1.0,
    y_offset: 0.0,
};

// ---------------------------------------------------------------------------
// Bow (`world/item/BowItem`)
// ---------------------------------------------------------------------------

/// `BowItem.MAX_DRAW_DURATION` (`BowItem`).
pub const BOW_MAX_DRAW_DURATION: i32 = 20;
/// `BowItem.DEFAULT_RANGE` (`BowItem`).
pub const BOW_DEFAULT_RANGE: i32 = 15;
/// `BowItem.getUseDuration` (`BowItem`).
pub const BOW_USE_DURATION: i32 = 72000;
/// Arrow damage base (`AbstractArrow`).
pub const ARROW_BASE_DAMAGE: f64 = 2.0;
/// Bow arrow launch = `power * 3.0` (`BowItem`).
pub const BOW_LAUNCH_POWER: f32 = 3.0;
/// Bow inaccuracy (`BowItem` `1.0F`).
pub const BOW_INACCURACY: f32 = 1.0;
/// Minimum power to release (`BowItem` `pow < 0.1` fails).
pub const BOW_MIN_POWER: f32 = 0.1;

/// `BowItem.getPowerForTime(timeHeld)` (`BowItem`):
/// `t = timeHeld/20; pow = (t*t + 2t)/3` clamped to 1.
#[inline]
pub fn bow_power_for_time(time_held: i32) -> f32 {
    let t = time_held as f32 / 20.0;
    let pow = (t * t + t * 2.0) / 3.0;
    pow.min(1.0)
}

/// Whether a bow release actually fires (`releaseUsing` gate) and whether the
/// arrow is a crit (`pow == 1.0F`, `BowItem`).
#[inline]
pub fn bow_release(time_held: i32) -> Option<bool> {
    let pow = bow_power_for_time(time_held);
    if pow < BOW_MIN_POWER {
        None
    } else {
        Some(pow == 1.0)
    }
}

/// `AbstractArrow.onHitEntity` damage (`AbstractArrow`):
/// `ceil(clamp(|v| * arrow_damage, 0, 2^31-ish))`, then crit adds
/// `random.nextInt(damage/2 + 2)`. Power enchant modifies `arrow_damage`
/// upstream (`EnchantmentHelper.modifyDamage` — handled by the enchant module).
#[inline]
pub fn arrow_damage(speed: f64, base_damage: f64) -> i32 {
    // `float pow = (float)this.getDeltaMovement().length()` (AbstractArrow): the speed is a float first.
    let pow = speed as f32 as f64;
    (pow * base_damage).clamp(0.0, 2_147_483_647.0).ceil() as i32
}

/// Crit bonus (`AbstractArrow`): `damage += random.nextInt(damage/2 + 2)`
/// clamped to `i32::MAX`.
#[inline]
pub fn arrow_crit_damage<R: rand::Rng>(damage: i32, random: &mut R) -> i32 {
    let bonus = random.random_range(0..=(damage / 2 + 2 - 1).max(0));
    damage.saturating_add(bonus)
}

/// `AbstractArrow.doKnockback` (`AbstractArrow`):
/// `dir = (vx, 0, vz).normalize * kb * 0.6 * (1 - KB_RESIST)`, `push(x, 0.1, z)`.
/// `kb` is the post-enchant knockback level (`modifyKnockback`, 0 by default).
#[inline]
pub fn arrow_knockback(delta: Vec3, knockback_level: f32, knockback_resistance: f64) -> Option<Vec3> {
    if knockback_level <= 0.0 {
        return None;
    }
    let flat = Vec3::new(delta.x, 0.0, delta.z).normalize();
    let movement = flat.scale(knockback_level as f64 * 0.6 * (1.0 - knockback_resistance).max(0.0));
    // `movement.lengthSqr() > 0.0` (AbstractArrow): a zero horizontal push pushes nothing.
    if movement.x * movement.x + movement.z * movement.z > 0.0 {
        Some(Vec3::new(movement.x, 0.1, movement.z))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Crossbow (`world/item/CrossbowItem`)
// ---------------------------------------------------------------------------

/// `CrossbowItem` base charge seconds (`CrossbowItem` → `1.25F`).
pub const CROSSBOW_CHARGE_SECONDS: f32 = 1.25;
/// `ARROW_POWER` / `FIREWORK_POWER` (`CrossbowItem`).
pub const CROSSBOW_ARROW_POWER: f32 = 3.15;
/// Firework charge power.
pub const CROSSBOW_FIREWORK_POWER: f32 = 1.6;
/// Crossbow uncertainty (`performShooting` passes `1.0F`).
pub const CROSSBOW_INACCURACY: f32 = 1.0;
/// `CrossbowItem.getDefaultProjectileRange` (`CrossbowItem`).
pub const CROSSBOW_DEFAULT_RANGE: i32 = 8;
/// `CrossbowItem.getUseDuration` (`CrossbowItem`).
pub const CROSSBOW_USE_DURATION: i32 = 72000;

/// `EnchantmentHelper.modifyCrossbowChargingTime` — quick_charge data-driven
/// modifier: `-0.25` per level (linear, `enchantment/quick_charge.json`).
/// Returns modified seconds. `quick_charge_level` is the resolved enchantment
/// level (the enchant module computes it).
#[inline]
pub fn crossbow_charge_seconds(quick_charge_level: i32) -> f32 {
    (CROSSBOW_CHARGE_SECONDS - 0.25 * quick_charge_level.max(0) as f32).max(0.0)
}

/// `CrossbowItem.getChargeDuration` (`CrossbowItem`):
/// `floor(seconds * 20)`. QC 0/1/2/3 → 25/20/15/10 ticks.
#[inline]
pub fn crossbow_charge_duration(quick_charge_level: i32) -> i32 {
    (crossbow_charge_seconds(quick_charge_level) * 20.0).floor() as i32
}

/// `CrossbowItem.getPowerForTime` (`CrossbowItem`):
/// `timeHeld / chargeDuration` clamped to 1.
#[inline]
pub fn crossbow_power_for_time(time_held: i32, quick_charge_level: i32) -> f32 {
    let dur = crossbow_charge_duration(quick_charge_level);
    if dur <= 0 {
        return 1.0;
    }
    (time_held as f32 / dur as f32).min(1.0)
}

/// `processProjectileCount` result for crossbow: `1 + multishot*2`.
#[inline]
pub fn crossbow_projectile_count(multishot_level: i32) -> i32 {
    1 + 2 * multishot_level.max(0)
}

/// `getShootingPower` (`CrossbowItem`) — fireworks fly slower.
#[inline]
pub fn crossbow_shooting_power(firework: bool) -> f32 {
    if firework { CROSSBOW_FIREWORK_POWER } else { CROSSBOW_ARROW_POWER }
}

// ---------------------------------------------------------------------------
// Trident (`world/item/TridentItem` + `ThrownTrident`)
// ---------------------------------------------------------------------------

/// `TridentItem.THROW_THRESHOLD_TIME` (`TridentItem`).
pub const TRIDENT_THROW_THRESHOLD: i32 = 10;
/// `TridentItem.BASE_DAMAGE` — melee base 8.0 (`TridentItem`).
pub const TRIDENT_BASE_DAMAGE: f32 = 8.0;
/// `TridentItem.PROJECTILE_SHOOT_POWER` (`TridentItem`).
pub const TRIDENT_PROJECTILE_POWER: f32 = 2.5;
/// Trident attack-speed attribute (`TridentItem`).
pub const TRIDENT_ATTACK_SPEED: f64 = -2.9000000953674316;
/// `ThrownTrident` hit speed-scaled damage = `baseDamage` like arrows
/// (`ThrownTrident.onHitEntity` → `AbstractArrow` path, damage 8.0).

/// `TridentItem.releaseUsing` gate (`TridentItem`): throwing needs
/// `timeHeld >= 10`. (Riptide intentionally not modelled — spec says not needed.)
#[inline]
pub fn trident_can_throw(time_held: i32) -> bool {
    time_held >= TRIDENT_THROW_THRESHOLD
}

/// Impaling bonus (`EnchantmentHelper.modifyDamage` `impaling` —
/// `+2.5/level` vs `SENSITIVE_TO_IMPALING` mobs only).
#[inline]
pub fn impaling_bonus(level: i32, sensitive: bool) -> f32 {
    if sensitive { 2.5 * level.max(0) as f32 } else { 0.0 }
}

// ---------------------------------------------------------------------------
// Ender pearl (`EnderpearlItem`, `ThrownEnderpearl`)
// ---------------------------------------------------------------------------

/// `EnderpearlItem` throw power (`EnderpearlItem`).
pub const ENDER_PEARL_POWER: f32 = 1.5;
/// Ender pearl inaccuracy.
pub const ENDER_PEARL_INACCURACY: f32 = 1.0;
/// `use_cooldown` on ender pearls (`ender_pearl.json` — 1.0 s = 20 ticks).
pub const ENDER_PEARL_COOLDOWN_TICKS: i32 = 20;
/// `ThrownEnderpearl.onHit` — `hurtServer(enderPearl(), 5.0F)` after teleport
/// (`ThrownEnderpearl`).
pub const ENDER_PEARL_DAMAGE: f32 = 5.0;
/// `ThrownEnderpearl` endermite spawn chance (`ThrownEnderpearl`).
pub const ENDERMITE_CHANCE: f64 = 0.05;
/// Portal particles on pearl hit (`ThrownEnderpearl`).
pub const ENDER_PEARL_PARTICLES: i32 = 32;

// ---------------------------------------------------------------------------
// Wind charge (`WindCharge`, `BreezeWindCharge`, `AbstractWindCharge`)
// ---------------------------------------------------------------------------

/// `WindCharge.RADIUS` (`WindCharge`).
pub const WIND_CHARGE_RADIUS: f32 = 1.2;
/// Player wind-charge knockback multiplier (`WindCharge`
/// `Optional.of(1.22F)`).
pub const WIND_CHARGE_KNOCKBACK_MULTIPLIER: f32 = 1.22;
/// `WindCharge.noDeflectTicks` (`WindCharge` — first 5 ticks
/// can't be deflected).
pub const WIND_CHARGE_NO_DEFLECT_TICKS: i32 = 5;
/// Direct-hit damage (`AbstractWindCharge` → `hurtServer(…, 1.0F)`).
pub const WIND_CHARGE_DAMAGE: f32 = 1.0;
/// `BreezeWindCharge.RADIUS` (`BreezeWindCharge`).
pub const BREEZE_WIND_CHARGE_RADIUS: f32 = 3.0;
/// Wind-charge bursts never break blocks: the `ExplosionDamageCalculator` is
/// `SimpleExplosionDamageCalculator(explodesBlocks=true /* but
/// interactsWithBlocks()=false via TRIGGER_BLOCK */, damagesEntities=false,
/// knockbackMultiplier=Some(1.22|default), immuneBlocks=#blocks_wind_charge_explosions)`
/// and `Level.ExplosionInteraction.TRIGGER` maps to `TRIGGER_BLOCK`
/// (`ServerLevel`), which `interactsWithBlocks()` treats as no
/// block work.
pub const WIND_CHARGE_INTERACTION: crate::explosion::BlockInteraction =
    crate::explosion::BlockInteraction::TriggerBlock;
/// `AbstractWindCharge.JUMP_SCALE` (`AbstractWindCharge`) — used by the
/// client's spring-out; kept for completeness.
pub const WIND_CHARGE_JUMP_SCALE: f64 = 0.25;

/// `WindChargedMobEffect.onMobRemoved` burst power (`WindChargedMobEffect`):
/// `3.0 + rand * 2.0`, `TRIGGER` interaction.
#[inline]
pub fn wind_charged_burst_power<R: rand::Rng>(random: &mut R) -> f32 {
    3.0 + random.random::<f32>() * 2.0
}

// ---------------------------------------------------------------------------
// Snowball / egg
// ---------------------------------------------------------------------------

/// `Snowball` damage: 3 vs `minecraft:blaze`, else 0 (`Snowball`).
pub const SNOWBALL_DAMAGE: f32 = 0.0;
/// `Snowball` blaze damage.
pub const SNOWBALL_DAMAGE_BLAZE: f32 = 3.0;
/// `ThrownEgg`/`Snowball` launch (`ThrowableItemProjectile` power 1.5, inacc 1.0).
pub const THROWABLE_POWER: f32 = 1.5;
/// `ThrownEgg` damage — always 0 (`ThrownEgg`).
pub const EGG_DAMAGE: f32 = 0.0;
/// Egg chicken spawn chance (`ThrownEgg`): 1/8 attempt, 1/32 of
/// those produce 4 chicks.
pub const EGG_CHICKEN_CHANCE: f64 = 0.125;
/// `ThrownEgg` four-chick chance.
pub const EGG_FOUR_CHICKENS_CHANCE: f64 = 1.0 / 32.0;

/// `LivingEntity.hurt` knockback for 0-damage hits is handled by the
/// damage module — the projectile side only reports the raw damage.

// ---------------------------------------------------------------------------
// Mace (`world/item/MaceItem`) — the fall-scaled melee bonus
// ---------------------------------------------------------------------------

/// `MaceItem.SMASH_ATTACK_FALL_THRESHOLD` (`MaceItem`).
pub const MACE_SMASH_THRESHOLD: f64 = 1.5;
/// `MaceItem.SMASH_ATTACK_HEAVY_THRESHOLD` — heavy sound/particles at 5
/// (`MaceItem`).
pub const MACE_HEAVY_THRESHOLD: f64 = 5.0;
/// `MaceItem.SMASH_ATTACK_KNOCKBACK_RADIUS` (`MaceItem`).
pub const MACE_KNOCKBACK_RADIUS: f64 = 3.5;
/// `MaceItem.SMASH_ATTACK_KNOCKBACK_POWER` (`MaceItem`).
pub const MACE_KNOCKBACK_POWER: f64 = 0.699999988079071;
/// `MaceItem` base attack damage (`MaceItem`).
pub const MACE_ATTACK_DAMAGE: i32 = 5;
/// `MaceItem` attack speed (`MaceItem`).
pub const MACE_ATTACK_SPEED: f64 = -3.4000000953674316;

/// `MaceItem.canSmashAttack` (`MaceItem`):
/// `fallDistance > 1.5 && !isFallFlying`.
#[inline]
pub fn can_smash_attack(fall_distance: f64, is_fall_flying: bool) -> bool {
    fall_distance > MACE_SMASH_THRESHOLD && !is_fall_flying
}

/// `MaceItem.getAttackDamageBonus` (`MaceItem`) — piecewise fall
/// bonus *before* enchant `modifyFallBasedDamage` (density) is added by the
/// enchant module: `4d` for d≤3, `12+2(d-3)` for d≤8, `22+(d-8)` after.
#[inline]
pub fn mace_fall_damage_bonus(fall_distance: f64) -> f64 {
    if fall_distance <= 3.0 {
        4.0 * fall_distance
    } else if fall_distance <= 8.0 {
        12.0 + 2.0 * (fall_distance - 3.0)
    } else {
        22.0 + (fall_distance - 8.0)
    }
}

/// `MaceItem.hurtEnemy` smash consequence (`MaceItem`): attacker Y
/// velocity forced to `0.01`, `setIgnoreFallDamageFromCurrentImpulse(true, …)`.
/// The knockback ring's per-target power (`MaceItem`):
/// `(3.5 - len) * 0.7 * (fallDistance > 5 ? 2 : 1) * (1 - KB_RESIST)`.
pub fn mace_knockback_power(
    attacker_fall_distance: f64,
    distance: f64,
    target_knockback_resistance: f64,
) -> f64 {
    (MACE_KNOCKBACK_RADIUS - distance)
        * MACE_KNOCKBACK_POWER
        * if attacker_fall_distance > MACE_HEAVY_THRESHOLD { 2.0 } else { 1.0 }
        * (1.0 - target_knockback_resistance)
}

/// `postHurtEnemy` — a smash resets the attacker's fall distance
/// (`MaceItem`).
#[inline]
pub fn mace_resets_fall_distance() -> bool {
    true
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------


/// Local extension so we don't need trait imports in the middle of
/// `shoot_from_rotation`.
trait Vec3Ext {
    fn normalize(self) -> Vec3;
    fn scale(self, s: f64) -> Vec3;
}

impl Vec3Ext for Vec3 {
    #[inline]
    fn normalize(self) -> Vec3 {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if len < 9.999_999_747_378_752e-6 {
            Vec3::ZERO
        } else {
            Vec3::new(self.x / len, self.y / len, self.z / len)
        }
    }

    #[inline]
    fn scale(self, s: f64) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
}

/// `new SmallFireball(level, mob, direction.normalize())` and `new LargeFireball(level, mob, direction.normalize(), power)`:
/// the goal normalizes the aim, then `AbstractHurtingProjectile.assignDirectionalMovement` normalizes it again and scales
/// by `accelerationPower` 0.1 (`AbstractHurtingProjectile, 180-183`). The second normalization moves the
/// last bit, so both run here in vanilla's order. `Vec3.normalize` (`Vec3`) is zero below 9.999999747378752E-6.
pub fn hurting_projectile_velocity(aim: Vec3) -> Vec3 {
    aim.normalize().normalize().scale(0.1)
}

/// `DamageType` for thrown-weapon hits.
pub const THROWN_DAMAGE_TYPE: DamageType = DamageType::EnderPearl; // thrown() generic — caller picks exact

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn bow_power_curve() {
        // BowItem.getPowerForTime — ground truth from the vanilla formula:
        // t=10 → (0.25+1)/3 = 0.41667; t=15 → (0.5625+1.5)/3 = 0.6875… wait —
        // compute exactly: (t*t + 2t)/3.
        assert_eq!(bow_power_for_time(0), 0.0);
        assert!((bow_power_for_time(10) - 0.41666666).abs() < 1e-6);
        assert!((bow_power_for_time(15) - 0.6875).abs() < 1e-6);
        assert!((bow_power_for_time(19) - 0.9341666).abs() < 1e-6);
        assert_eq!(bow_power_for_time(20), 1.0);
        assert_eq!(bow_power_for_time(30), 1.0); // clamped
        // release gate
        assert_eq!(bow_release(1), None); // pow 0.0037 < 0.1
        assert_eq!(bow_release(20), Some(true)); // crit
        assert_eq!(bow_release(19), Some(false));
    }

    #[test]
    fn arrow_damage_rules() {
        // arrow base 2.0, damage = ceil(|v| * dmg).
        assert_eq!(arrow_damage(3.0, ARROW_BASE_DAMAGE), 6); // full draw
        assert_eq!(arrow_damage(1.5, ARROW_BASE_DAMAGE), 3);
        // crit adds nextInt(damage/2+2) ∈ [0, d/2+1].
        let mut rng = rand::rngs::SmallRng::seed_from_u64(0);
        for _ in 0..64 {
            let d = arrow_crit_damage(6, &mut rng);
            assert!((6..=10).contains(&d)); // 6 + [0,4]
        }
    }

    #[test]
    fn crossbow_charge() {
        assert_eq!(crossbow_charge_duration(0), 25); // 1.25*20
        assert_eq!(crossbow_charge_duration(1), 20);
        assert_eq!(crossbow_charge_duration(2), 15);
        assert_eq!(crossbow_charge_duration(3), 10);
        assert_eq!(crossbow_power_for_time(25, 0), 1.0);
        assert_eq!(crossbow_power_for_time(12, 0), 0.48);
    }

    /// A stub whose `f64` draws are all `0.5`, so every `triangle` spread is
    /// exactly zero and the launch is the bare look vector.
    struct HalfRng;
    impl rand::RngCore for HalfRng {
        fn next_u32(&mut self) -> u32 {
            (self.next_u64() >> 32) as u32
        }
        fn next_u64(&mut self) -> u64 {
            1 << 63
        }
        fn fill_bytes(&mut self, dst: &mut [u8]) {
            dst.fill(0);
        }
    }

    /// Pitch exactly 90°: the π/2 residue of the sine table must not leak
    /// into the view vector (26.4 oracle, `parity_projectile` seed
    /// 3517751475823558877 — 18 launches diverge by that residue alone).
    #[test]
    fn view_vector_pitch_90_drops_pi_residue() {
        assert_eq!(crate::mth::cos_f32(90.0 * DEG_TO_RAD), 0.0);
        assert_eq!(crate::mth::sin_f32(90.0 * DEG_TO_RAD), 1.0);
        let view = calculate_view_vector(90.0, 33.0);
        assert_eq!(view.x, 0.0);
        assert_eq!(view.z, 0.0);
        assert_eq!(view.y, -1.0);
        // Yaw 45 at pitch 0: table entries 57344 / 8192 (nearest-step indices).
        let view = calculate_view_vector(0.0, 45.0);
        assert_eq!(view.x as f32, f32::from_bits(0xbf35_04f3));
        assert_eq!(view.z as f32, f32::from_bits(0x3f35_04f3));
        assert_eq!(view.y, 0.0);
    }

    #[test]
    fn riptide_push_pitch_90_is_straight_down() {
        let v = riptide_push(90.0, 33.0, 2.0);
        assert_eq!(v.x, 0.0);
        assert_eq!(v.z, 0.0);
        assert_eq!(v.y.to_bits(), (-2.0f64).to_bits());
    }

    /// The first oracle `from_rot` case (xRot -45, yRot 90, seed 2): with
    /// zero spread the z momentum is exactly the known shooter z — the
    /// π/2 residue in dir.z must not shift it by ~2.6e-16.
    #[test]
    fn shoot_from_rotation_yaw_90_drops_pi_residue() {
        let (delta, _, _) = shoot_from_rotation(
            -45.0,
            90.0,
            0.0,
            3.0,
            1.0,
            Vec3::new(0.25, 0.0, -0.5),
            false,
            false,
            &mut HalfRng,
        );
        assert_eq!(delta.z.to_bits(), (-0.5f64).to_bits());
    }

    #[test]
    fn multishot_fan_angles() {
        // ProjectileWeaponItem.shoot fan — multishot 1 → 3 projectiles at
        // 0/-10/+10 (alternating direction, index order [0,-10,+10]).
        assert_eq!(multishot_angles(1, 0.0), vec![0.0]);
        assert_eq!(multishot_angles(3, 10.0), vec![0.0, -10.0, 10.0]);
        assert_eq!(crossbow_projectile_count(1), 3);
    }

    #[test]
    fn trident_gate() {
        assert!(!trident_can_throw(9));
        assert!(trident_can_throw(10));
        assert_eq!(TRIDENT_BASE_DAMAGE, 8.0);
        assert_eq!(TRIDENT_PROJECTILE_POWER, 2.5);
    }

    #[test]
    fn pearl_numbers() {
        assert_eq!(ENDER_PEARL_DAMAGE, 5.0);
        assert_eq!(ENDER_PEARL_COOLDOWN_TICKS, 20); // 1.0s
    }

    #[test]
    fn wind_charge_params() {
        assert_eq!(WIND_CHARGE_RADIUS, 1.2);
        assert_eq!(WIND_CHARGE_KNOCKBACK_MULTIPLIER, 1.22);
        assert_eq!(WIND_CHARGE_DAMAGE, 1.0);
        assert_eq!(BREEZE_WIND_CHARGE_RADIUS, 3.0);
        let mut rng = rand::rngs::SmallRng::seed_from_u64(1);
        for _ in 0..32 {
            let p = wind_charged_burst_power(&mut rng);
            assert!((3.0..=5.0).contains(&p));
        }
    }

    #[test]
    fn mace_fall_curve() {
        // MaceItem.getAttackDamageBonus — 4d | 12+2(d-3) | 22+(d-8).
        assert_eq!(mace_fall_damage_bonus(2.0), 8.0);
        assert_eq!(mace_fall_damage_bonus(3.0), 12.0);
        assert_eq!(mace_fall_damage_bonus(5.0), 16.0);
        assert_eq!(mace_fall_damage_bonus(8.0), 22.0);
        assert_eq!(mace_fall_damage_bonus(10.0), 24.0);
        assert!(!can_smash_attack(1.5, false));
        assert!(can_smash_attack(2.0, false));
        assert!(!can_smash_attack(3.0, true)); // fall flying
    }

    #[test]
    fn launch_math_direction() {
        // shootFromRotation at yaw=0,pitch=0 → -z… actually +z for yaw 0?
        // vanilla: xd=-sin(0)*cos(0)=0, yd=-sin(0)=0, zd=cos(0)*cos(0)=1 → +z.
        let mut rng = rand::rngs::SmallRng::seed_from_u64(42);
        let (delta, yaw, _pitch) = shoot_from_rotation(
            0.0,
            0.0,
            0.0,
            3.0,
            0.0, // zero uncertainty → exact +z * 3
            Vec3::ZERO,
            true,
            false,
            &mut rng,
        );
        assert_eq!(delta.z, 3.0);
        assert_eq!(delta.x, 0.0);
        assert_eq!(yaw, 0.0);
        // pitched up 90° → -y.
        let (delta, _, _) =
            shoot_from_rotation(90.0, 0.0, 0.0, 1.0, 0.0, Vec3::ZERO, true, false, &mut rng);
        assert!((delta.y + 1.0).abs() < 1e-6);
    }

    /// `Projectile` #2 (`misc.disable-relative-projectile-velocity`)
    /// + the `Vec3.isFinite()` guard.
    #[test]
    fn relative_velocity_knob() {
        let mut rng = rand::rngs::SmallRng::seed_from_u64(7);
        let shooter = Vec3::new(0.25, -0.5, 0.75);
        // Vanilla: the shooter's momentum is inherited (Y only while airborne).
        let (delta, _, _) =
            shoot_from_rotation(0.0, 0.0, 0.0, 3.0, 0.0, shooter, false, false, &mut rng);
        assert!((delta.x - 0.25).abs() < 1e-12);
        assert!((delta.y + 0.5).abs() < 1e-12);
        assert!((delta.z - 3.75).abs() < 1e-12);
        // Paper knob: the momentum is dropped.
        let (delta, _, _) =
            shoot_from_rotation(0.0, 0.0, 0.0, 3.0, 0.0, shooter, false, true, &mut rng);
        assert_eq!(delta, Vec3::new(0.0, 0.0, 3.0));
        // Non-finite shooter movement is zeroed regardless of the knob.
        let nan = Vec3::new(f64::NAN, 0.0, f64::INFINITY);
        let (delta, _, _) = shoot_from_rotation(0.0, 0.0, 0.0, 3.0, 0.0, nan, false, false, &mut rng);
        assert_eq!(delta, Vec3::new(0.0, 0.0, 3.0));
    }
}

#[cfg(test)]
mod hurting_projectile_velocity_tests {
    use super::*;

    /// The fireball's velocity is normalized twice: the goal's `direction.normalize()` (`Blaze`,
    /// `Ghast`), then `assignDirectionalMovement`'s `normalize().scale(0.1)` (`AbstractHurtingProjectile`).
    /// For this aim the second pass moves the last bit, so one normalization does not match vanilla.
    #[test]
    fn the_fireball_velocity_normalizes_the_aim_twice() {
        let v = hurting_projectile_velocity(Vec3::new(-0.4898619485211566, -0.009129825816118098, -0.10101787042252375));
        assert_eq!(v.x.to_bits(), (-0.09792291343701906_f64).to_bits());
        assert_eq!(v.y.to_bits(), (-0.001825043046894635_f64).to_bits());
        assert_eq!(v.z.to_bits(), (-0.020193371236201615_f64).to_bits());
    }

    /// `Vec3.normalize` is zero below 9.999999747378752E-6 (`Vec3`), not at 1e-5 as the nether code had it.
    #[test]
    fn a_short_aim_has_no_velocity_only_below_vanilla_s_threshold() {
        let zero = hurting_projectile_velocity(Vec3::new(9.99999e-6, 0.0, 0.0));
        assert_eq!((zero.x, zero.y, zero.z), (0.0, 0.0, 0.0));
        let short = hurting_projectile_velocity(Vec3::new(9.9999998e-6, 0.0, 0.0));
        assert_eq!(short.x, 0.1);
    }

    /// The ghast's old 1e-4 threshold dropped aims of 5e-5 blocks that vanilla still fires.
    #[test]
    fn a_ghast_aim_of_five_ten_thousandths_of_a_block_still_fires() {
        assert_eq!(hurting_projectile_velocity(Vec3::new(5e-5, 0.0, 0.0)).x, 0.1);
    }
}

#[cfg(test)]
mod entity_stream_effect_draw_tests {
    use super::*;
    use mc_random::LegacyRandomSource;

    /// The arrow hit-ground pitch is one float draw with the vanilla formula,
    /// and the stream afterwards is exactly one float further on.
    #[test]
    fn arrow_hit_pitch_draws_one_float() {
        let mut got = LegacyRandomSource::new(7);
        let pitch = arrow_hit_ground_pitch(&mut got);
        let mut want = LegacyRandomSource::new(7);
        assert_eq!(pitch.to_bits(), (1.2f32 / (want.next_float() * 0.2f32 + 0.9f32)).to_bits());
        assert_eq!(got.next_double().to_bits(), want.next_double().to_bits());
    }

    /// The deflect turn is one float draw (`170 + f * 20`).
    #[test]
    fn arrow_deflect_turn_draws_one_float() {
        let mut got = LegacyRandomSource::new(7);
        let turn = arrow_deflect_turn(&mut got);
        let mut want = LegacyRandomSource::new(7);
        assert_eq!(turn.to_bits(), (170.0f32 + want.next_float() * 20.0f32).to_bits());
        assert_eq!(got.next_double().to_bits(), want.next_double().to_bits());
    }

    /// Extinguish and splash pitches are two-float draws with their formulas.
    #[test]
    fn extinguish_and_splash_pitches_draw_two_floats() {
        let mut got = LegacyRandomSource::new(11);
        let pitch = extinguish_pitch(&mut got);
        let mut want = LegacyRandomSource::new(11);
        assert_eq!(pitch.to_bits(), (1.6 + (want.next_float() - want.next_float()) * 0.4).to_bits());
        let mut got = LegacyRandomSource::new(11);
        let pitch = splash_pitch(&mut got);
        let mut want = LegacyRandomSource::new(11);
        assert_eq!(pitch.to_bits(), (1.0 + (want.next_float() - want.next_float()) * 0.4).to_bits());
        assert_eq!(got.next_double().to_bits(), want.next_double().to_bits());
    }

    /// A water entry draws the splash pitch, then five doubles per bubble
    /// particle, `ceil(1 + half_width * 40)` particles.
    #[test]
    fn water_entry_splash_draws_pitch_then_bubble_doubles() {
        let half_width = 0.25;
        let mut got = LegacyRandomSource::new(3);
        let (pitch, particles, bubbles, splash) = water_entry_splash(&mut got, half_width);
        assert!(bubbles.y > 0.0 && bubbles.y < 0.2);
        assert_eq!(splash.y, 0.0);
        let mut want = LegacyRandomSource::new(3);
        let want_pitch = 1.0 + (want.next_float() - want.next_float()) * 0.4;
        assert_eq!(particles, (1.0 + half_width * 40.0).ceil() as usize);
        for _ in 0..particles * 5 {
            want.next_double();
        }
        assert_eq!(pitch.to_bits(), want_pitch.to_bits());
        assert_eq!(got.next_double().to_bits(), want.next_double().to_bits());
    }

    /// The egg hatch draws `nextInt(8)`, and the `nextInt(32)` sub-roll only
    /// on a hatch: across seeds the shared count and the following stream
    /// position match the manual two-step replay, and all three count arms
    /// (0, 1, 4) occur.
    #[test]
    fn egg_hatch_count_matches_manual_replay() {
        // Adjacent small Java seeds share the first high bits. Use a
        // known seed for each outcome, including the four-chick roll.
        for (seed, expected) in [(0, 0), (4096, 1), (4104, 4)] {
            let mut got = LegacyRandomSource::new(seed);
            assert_eq!(egg_hatch_count(&mut got), expected, "seed {seed}");
            let mut want = LegacyRandomSource::new(seed);
            want.next_int_bound(8);
            if expected != 0 {
                want.next_int_bound(32);
            }
            assert_eq!(got.next_double().to_bits(), want.next_double().to_bits(), "seed {seed}");
        }
    }

    /// The pearl's portal particles are 32 `(double, gaussian, gaussian)`
    /// triples in draw order, after which the stream matches the manual replay.
    #[test]
    fn pearl_particle_draws_match_manual_replay() {
        let mut got = LegacyRandomSource::new(5);
        let draws = pearl_portal_particle_draws(&mut got);
        let mut want = LegacyRandomSource::new(5);
        for draw in &draws {
            assert_eq!(draw.0.to_bits(), want.next_double().to_bits());
            assert_eq!(draw.1.to_bits(), want.next_gaussian().to_bits());
            assert_eq!(draw.2.to_bits(), want.next_gaussian().to_bits());
        }
        assert_eq!(got.next_double().to_bits(), want.next_double().to_bits());
    }

    /// The live server's `GameRng` runs the same functions: deterministic per
    /// seed, hatch counts bounded, pearl draws finite.
    #[test]
    fn game_rng_runs_the_effect_draws() {
        let mut a = mc_random::GameRng::from_seed(10);
        let mut b = mc_random::GameRng::from_seed(10);
        assert_eq!(egg_hatch_count(&mut a), egg_hatch_count(&mut b));
        let draws_a = pearl_portal_particle_draws(&mut a);
        let draws_b = pearl_portal_particle_draws(&mut b);
        assert_eq!(draws_a, draws_b);
        assert!(draws_a.iter().all(|(y, gx, gz)| y.is_finite() && gx.is_finite() && gz.is_finite()));
        let mut c = mc_random::GameRng::from_seed(1);
        assert!(matches!(egg_hatch_count(&mut c), 0 | 1 | 4));
    }
}
