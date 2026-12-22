//! Per-tick entity kinematics: gravity, drag, water behavior, and
//! move-vs-raycast collision reporting for free-moving entities.
//!
//! Each `step_*` mirrors one vanilla `tick()`'s physics core (particles,
//! merging, aging, sounds, and targeting/AI are the server's job):
//! `ItemEntity`, `ExperienceOrb`,
//! `projectile/arrow/AbstractArrow` (+`ThrownTrident` water
//! override), `projectile/ThrowableProjectile`,
//! `projectile/throwableitemprojectile/AbstractThrownPotion`
//! (gravity `0.05`) and `ThrownExperienceBottle` (`0.07`),
//! `projectile/hurtingprojectile/AbstractHurtingProjectile` +
//! `windcharge/AbstractWindCharge` (no gravity), `item/PrimedTnt`,
//! `vehicle/minecart/AbstractMinecart::comeOffTrack` (rail-less motion).

use crate::restitution::{restitute_movement_after_collisions, BounceInput, MoveCollisions};
use mc_data::math::{Aabb, BlockPos, Vec3};

/// Vanilla's `0.99F`, `0.98F` and `0.8F` drag/inertia constants are `float`s.
/// In double arithmetic they enter widened (`(double) 0.99F` is
/// `0.9900000095367432`), not as the nearest double to 0.99: the lockstep
/// oracle diverges from `0.99` by ~4e-9 per tick on every arrow, throwable,
/// TNT and item (`AbstractArrow.INERTIA`, `ThrowableProjectile.getInertia`,
/// `PrimedTnt`/`ItemEntity` `0.98F` friction).
const INERTIA_99: f64 = 0.99_f32 as f64;
const FRICTION_98: f64 = 0.98_f32 as f64;


use crate::collide::collide_dyn;
use crate::{fluid, AabbExt, BlockGetter, CollisionFlags};

/// Which physics model to step. Variants group entities that share an exact
/// per-tick formula; gravity differences (potion `0.05`, xp bottle `0.07`)
/// are parameters on [`Kinematics`], not variants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepKind {
    /// `ItemEntity`: gravity `0.04`, water/lava float paths, `move`, ground
    /// friction `block * 0.98`, air drag `0.98`, ground bounce `-0.5` Y.
    Item,
    /// `ExperienceOrb` free physics (attraction skipped): eye-in-water float,
    /// gravity `0.03` when unobstructed, lava hop, `move`, `0.98` drag,
    /// ground bounce `-0.4 * fallSpeed` when `fallSpeed < -gravity`.
    ExperienceOrb,
    /// `AbstractArrow` flight: water inertia (`0.6`, trident `0.99`) applied
    /// BEFORE the move, air `0.99` AFTER, gravity `0.05` after drag.
    /// In-ground stick detection included.
    Arrow,
    /// `ThrowableProjectile` (snowball/egg/ender pearl): gravity `0.03` then
    /// inertia (`0.8` water / `0.99` air) BEFORE the move; position advances
    /// by raycast teleport (`setPos`), not `move`.
    Throwable,
    /// Splash/lingering potion: same as [`StepKind::Throwable`] with gravity
    /// `0.05` (`AbstractThrownPotion`); xp bottle uses `0.07` via
    /// [`Kinematics::gravity_override`].
    Potion,
    /// Wind charge (`AbstractWindCharge` over `AbstractHurtingProjectile`):
    /// accel `0`, inertia `1.0` both media, NO gravity, raycast teleport.
    WindCharge,
    /// `PrimedTnt`: gravity `0.04`, `move`, `0.98` drag, grounded
    /// `(0.7, -0.5, 0.7)` bounce. Fuse countdown stays server-side.
    Tnt,
    /// Rail-less minecart (`comeOffTrack`): horizontal clamp to `max_speed`,
    /// grounded `* 0.5` pre-move, `move`, airborne `* 0.95` post-move.
    /// Gravity (`0.04`, `0.005` in water`) is applied by the caller via
    /// `apply_gravity` BEFORE the step, matching `OldMinecartBehavior.tick`.
    MinecartOffRail,
    /// `LivingEntity.travelInAir` physics core (`LivingEntity`,
    /// 26.2): friction from the block below while grounded, `move`, then
    /// gravity applied to the moved Y before scaling by
    /// `blockFriction * computeModifiedFriction(0.91, AIR_DRAG_MODIFIER)`
    /// (horizontal) / `computeModifiedFriction(0.98, AIR_DRAG_MODIFIER)`
    /// (vertical). The AI input `moveRelative` is
    /// applied by the caller before the step; a mob with no goals has zero
    /// input and only falls.
    Living,
}

/// Mutable per-entity physics state stepped by the `step_*` functions.
#[derive(Clone, Debug)]
pub struct Kinematics {
    /// Entity center position (feet for most entities — the caller defines
    /// the convention; `aabb` derives the box from it).
    pub pos: Vec3,
    /// Current velocity (`getDeltaMovement`).
    pub vel: Vec3,
    /// `maxUpStep()` in blocks (`0.0` for these entities; players pass
    /// `0.6` through [`collide`] directly).
    pub step_height: f32,
    /// `onGround()` flag entering the tick.
    pub on_ground: bool,
    /// Half-extents of the entity box around `pos` (arrow `0.25/0.25`,
    /// item/snowball/potion `0.125/0.125`, orb `0.25/0.25`, wind charge
    /// `0.15625/0.15625` (0.3125²), TNT `0.49/0.49`, minecart `0.49/0.35`
    /// — vanilla `EntityType` sizes; see `default_half_extents`).
    pub half: Vec3,
    /// Whether the entity was in ground (arrows): sticky until moved.
    pub in_ground: bool,
    /// Ticks alive (arrow water-margin, despawn is server-side).
    pub tick_count: i32,
    /// Override for `getDefaultGravity` (potion `0.05`, xp bottle `0.07`).
    /// `None` selects the kind default.
    pub gravity_override: Option<f64>,
    /// Trident/live override for arrow water inertia (`0.99`).
    pub water_inertia_override: Option<f32>,
    /// `AbstractHurtingProjectile.accelerationPower` (wind charges): speed added along the motion
    /// before the inertia each tick (`applyInertia`, AbstractHurtingProjectile).
    pub acceleration_power: f64,
    /// `noPhysics` (arrows with `NoGravity`/spectator path): teleport only.
    pub no_physics: bool,
    /// Kind selecting the formula.
    pub kind: StepKind,
}

/// Collision outcome of one physics step.
#[derive(Clone, Debug, PartialEq)]
pub struct StepResult {
    /// Movement actually applied this tick.
    pub applied: Vec3,
    /// Block-collision flags from [`collide`] (meaningful for `move`-based
    /// kinds; for raycast kinds use `block_hit` instead).
    pub flags: CollisionFlags,
    /// `onGround()` after the step (`flags.on_ground` for move kinds;
    /// raycast kinds never set ground).
    pub on_ground: bool,
    /// Block ray hit for raycast kinds (arrow / throwable / potion / wind).
    pub block_hit: Option<crate::BlockHit>,
    /// Whether an arrow stuck into a block this tick.
    pub stuck_in_ground: bool,
    /// `ItemEntity.tick` resting skip (`ItemEntity`): the move and the friction did not run this tick, so
    /// the block effects replay the last moved segment (`applyEffectsFromBlocksForLastMovements`), not this tick's.
    pub rest_skip: bool,
}

impl Kinematics {
    /// Default half-extents for a vanilla entity type registry name
    /// (width/2, height/2, width/2 from `EntityType` sizes).
    pub fn default_half_extents(entity_type: &str) -> Vec3 {
        // Vanilla `EntityType` sizes (26.1.2): item 0.25×0.25, orb 0.5×0.5,
        // arrow/trident 0.5×0.5, snowball/egg/pearl/potion/xp-bottle
        // 0.25×0.25, wind charge 0.6125 (0.3125² box → half 0.15625… see
        // below), TNT 0.98×0.98, minecart 0.98×0.7.
        //
        // The sizes are f32 (`EntityDimensions`), and the AI derives an
        // entity's feet position from the same f32 record (`MobData::dims`),
        // so the halves MUST be computed the same way: dividing the f64
        // literal 1.95 by 2 gives 0.975 while `1.95f32 as f64 / 2.0` gives
        // 0.97500002384185791. A 2.4e-8 divergence is invisible to collision
        // but flips exact-touch tests (`MoveControl`'s "feet inside the block
        // below" check), which made standing mobs jump every tick.
        let (w, h) = match entity_type {
            "minecraft:item" => (0.25, 0.25),
            "minecraft:experience_orb" => (0.5, 0.5),
            "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:trident" => (0.5, 0.5),
            "minecraft:snowball" | "minecraft:egg" | "minecraft:ender_pearl" | "minecraft:ice_ball"
            | "minecraft:splash_potion" | "minecraft:lingering_potion"
            | "minecraft:experience_bottle" => (0.25, 0.25),
            "minecraft:wind_charge" | "minecraft:breeze_wind_charge" => (0.3125, 0.3125),
            "minecraft:tnt" => (0.98, 0.98),
            "minecraft:minecart" | "minecraft:chest_minecart" | "minecraft:tnt_minecart" => {
                (0.98, 0.7)
            }
            // Living mobs (`EntityType` `.sized(w, h)`): zombie 0.6×1.95,
            // creeper 0.6×1.7, slime 0.52×0.52 (scaled by size at the call
            // site), sheep 0.9×1.3, cow 0.9×1.4, pig 0.9×0.9.
            "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:frostbite" => (0.6, 1.95),
            "minecraft:creeper" => (0.6, 1.7),
            "minecraft:slime" | "minecraft:magma_cube" => (0.52, 0.52),
            "minecraft:sheep" => (0.9, 1.3),
            "minecraft:cow" | "minecraft:mooshroom" => (0.9, 1.4),
            "minecraft:pig" => (0.9, 0.9),
            // M2 hostiles: spider 1.4×0.9, cave spider 0.7×0.5, enderman
            // 0.6×2.9, witch 0.6×1.95 (Raider), silverfish/endermite
            // 0.4×0.3, phantom 0.9×0.5 (scaled by `Phantom.getDimensions`).
            "minecraft:spider" => (1.4, 0.9),
            "minecraft:cave_spider" => (0.7, 0.5),
            "minecraft:enderman" => (0.6, 2.9),
            "minecraft:witch" => (0.6, 1.95),
            "minecraft:silverfish" | "minecraft:endermite" => (0.4, 0.3),
            "minecraft:phantom" => (0.9, 0.5),
            // Everything else resolves through the generated entity table
            // (`EntityType.getDimensions()`), so collision and wire boxes
            // agree with `mc_data` for every type.
            other => mc_data::entity::EntityType::from_name(other)
                .map(|t| (t.width(), t.height()))
                .unwrap_or((0.5, 0.5)),
        };
        Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0)
    }

    /// Current bounding box.
    pub fn aabb(&self) -> Aabb {
        Aabb::new(
            self.pos.x - self.half.x,
            self.pos.y - self.half.y,
            self.pos.z - self.half.z,
            self.pos.x + self.half.x,
            self.pos.y + self.half.y,
            self.pos.z + self.half.z,
        )
    }

    fn gravity(&self) -> f64 {
        if let Some(g) = self.gravity_override {
            return g;
        }
        match self.kind {
            StepKind::Item | StepKind::Tnt => 0.04,
            StepKind::ExperienceOrb | StepKind::Throwable => 0.03,
            StepKind::Arrow | StepKind::Potion => 0.05,
            StepKind::WindCharge => 0.0,
            StepKind::MinecartOffRail => 0.04,
            // `LivingEntity.getEffectiveGravity` = the `gravity` attribute
            // (0.08 default, LivingEntity); callers may override
            // via `gravity_override` for attribute changes.
            StepKind::Living => 0.08,
        }
    }

    /// Vanilla `Entity.applyGravity`: `vel.y -= gravity` unless zero.
    pub fn apply_gravity(&mut self) {
        let g = self.gravity();
        if g != 0.0 {
            self.vel.y -= g;
        }
    }
}

/// `Entity.move` tail (`Entity`): after every `move` the
/// horizontal delta is multiplied by `getBlockSpeedFactor`
/// (`Entity`) — soul sand's `speedFactor(0.4F)`
/// (`Blocks`) is the slow anything moving over or inside it
/// feels. The raycast kinds (arrow / throwable / potion / wind charge)
/// step via `setPos`, never call `move`, and have no such tail — only the
/// `move`-based kinds apply this. Lookup is at the entity feet
/// (`state.pos` is the box centre).
fn move_tail_speed_factor(state: &Kinematics, getter: &dyn BlockGetter, v: Vec3) -> Vec3 {
    let sf = fluid::block_speed_factor_dyn(
        Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z),
        getter,
    );
    if sf == 1.0 {
        v
    } else {
        Vec3::new(v.x * sf as f64, v.y, v.z * sf as f64)
    }
}

/// One physics tick for `kind == Item | ExperienceOrb | Tnt |
/// MinecartOffRail` (the `move`-based entities). Dispatches on
/// `state.kind`; raycast kinds must use [`step_raycast`].
#[inline(always)]
pub fn step_move<G: BlockGetter>(state: &mut Kinematics, getter: &G) -> StepResult {
    step_move_dyn(state, getter)
}

/// Non-generic core of [`step_move`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_move_dyn(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    match state.kind {
        StepKind::Item => step_item(state, getter),
        StepKind::ExperienceOrb => step_orb_dyn(state, getter, None),
        StepKind::Arrow => step_arrow(state, getter),
        StepKind::Throwable | StepKind::Potion | StepKind::WindCharge => {
            step_raycast_dyn(state, getter)
        }
        StepKind::Tnt => step_tnt(state, getter),
        // Vanilla `OldMinecartBehavior.getMaxSpeed`: 0.4 out of water
        // (`NewMinecartBehavior`: gamerule speed). Rail-less default 0.4.
        StepKind::MinecartOffRail => step_minecart_off_rail_dyn(state, getter, 0.4),
        StepKind::Living => step_living_dyn(state, getter),
    }
}

/// One physics tick for the raycast kinds (arrow / throwable / potion /
/// wind). Dispatches on `state.kind`; move kinds must use [`step_move`].
///
/// The step does not apply the fluid currents of `Entity.updateFluidInteraction` (`Entity`): that runs
/// at the end of a projectile's tick, after its facing (a throwable faces before it, `Projectile.updateRotation`), so
/// the caller applies [`fluid::entity_current_push`] to the velocity afterwards. An arrow is pushed only when the tick
/// neither started stuck nor hit a block (`AbstractArrow.tick` skips `super.tick()` on its in-ground branch and
/// `isPushedByFluid` is `!isInGround()`); a throwable is pushed every tick, hit or not.
#[inline(always)]
pub fn step_raycast<G: BlockGetter>(state: &mut Kinematics, getter: &G) -> StepResult {
    step_raycast_dyn(state, getter)
}

/// Non-generic core of [`step_raycast`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_raycast_dyn(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    match state.kind {
        StepKind::Arrow => step_arrow(state, getter),
        // `ThrowableProjectile.getDefaultGravity()` is 0.03, but
        // `LlamaSpit` overrides it to 0.06 — the override is the same
        // hook the Potion arm below uses (`Kinematics::gravity_override`,
        // mirroring `Entity.getDefaultGravity` overrides per subclass).
        StepKind::Throwable => {
            let g = state.gravity_override.unwrap_or(0.03);
            // `ThrowableProjectile.tick` applies gravity, then inertia
            // (`ThrowableProjectile`). `LlamaSpit` overrides the
            // gravity and keeps the inertia-first order (`LlamaSpit`).
            let gravity_first = state.gravity_override.is_none();
            step_throwable(state, getter, g, 0.8_f32, 0.99_f32, gravity_first)
        }
        StepKind::Potion => {
            let g = state.gravity_override.unwrap_or(0.05);
            step_throwable(state, getter, g, 0.8_f32, 0.99_f32, true)
        }
        StepKind::WindCharge => step_wind_charge(state, getter),
        _ => step_move_dyn(state, getter),
    }
}

/// `ItemEntity.tick` physics core: float paths when deeply submerged,
/// else gravity; `move`; drag (`blockFriction * 0.98` grounded with
/// `getOnPos(0.999999)`, else `0.98`); ground bounce `Y *= -0.5`.
fn step_item(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    step_item_impl(state, getter, None, 0, &mut None)
}

/// `ItemEntity.tick` for an item whose vanilla lane is `lane` = `tickCount + getId()` (the post-increment tick count
/// plus the entity id). The resting-item branch (`ItemEntity`) skips the move and the friction on three
/// of every four ticks: `lane % 4 != 0`. Lane 0 never skips, which is what `step_move` (no entity id) keeps.
#[inline(always)]
pub fn step_item_lane<G: BlockGetter>(state: &mut Kinematics, getter: &G, lane: i32) -> StepResult {
    step_item_impl(state, getter, None, lane, &mut None)
}

/// [`step_item_lane`] that also reports the movement the step recorded, for the item's lava replay: `Some(requested)`
/// when the collided move was recorded (`Entity.move`, `Entity`, with its original `delta`), `None` when the step
/// did not record one (the resting skip, the no-physics branch).
#[inline(always)]
pub fn step_item_lane_recording<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    lane: i32,
    requested: &mut Option<Vec3>,
) -> StepResult {
    step_item_impl(state, getter, None, lane, requested)
}

/// `ItemEntity.tick` with the `moveTowardsClosestSpace` push-out the caller computed for an
/// item inside a full collision shape (`Entity`, `ItemEntity`):
/// `(axis, signed speed)`, axis 0/1/2 = x/y/z. The velocity is applied after gravity (whose
/// result the 0.75x scale on the other axes reads) and the move skips collision
/// (`Entity.move`'s noPhysics branch).
#[inline(always)]
pub fn step_item_push_out<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    push_out: (u8, f64),
    lane: i32,
) -> StepResult {
    state.no_physics = true;
    step_item_impl(state, getter, Some(push_out), lane, &mut None)
}

#[inline(never)]
fn step_item_impl(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    push_out: Option<(u8, f64)>,
    lane: i32,
    requested_out: &mut Option<Vec3>,
) -> StepResult {
    let aabb = state.aabb();
    if fluid::is_in_water_dyn(aabb, getter)
        && fluid::fluid_height_dyn(aabb, getter, fluid::FluidKind::Water) > 0.10000000149011612
    {
        // `setUnderwaterMovement` (`setFluidMovement(0.99)`).
        item_fluid_move(state, 0.9900000095367432);
    } else if fluid::is_in_lava_dyn(aabb, getter)
        && fluid::fluid_height_dyn(aabb, getter, fluid::FluidKind::Lava) > 0.10000000149011612
    {
        item_fluid_move(state, 0.949999988079071);
    } else {
        state.apply_gravity();
    }

    // `ItemEntity.tick` (`ItemEntity`): while the deflated box intersects a
    // collision shape the item moves without collision, with the `moveTowardsClosestSpace`
    // velocity (`Entity`) the caller computed — applied after gravity, whose
    // result the 0.75x scale on the other axes reads.
    if let Some((axis, speed)) = push_out {
        let scaled = Vec3::new(state.vel.x * 0.75, state.vel.y * 0.75, state.vel.z * 0.75);
        state.vel = match axis {
            0 => Vec3::new(speed, scaled.y, scaled.z),
            1 => Vec3::new(scaled.x, speed, scaled.z),
            _ => Vec3::new(scaled.x, scaled.y, speed),
        };
    }
    // `ItemEntity.tick` (`ItemEntity`): a resting item skips the move, and with it the friction below,
    // on three of every four ticks. The test reads the velocity after gravity and the push-out.
    let horizontal_sq = state.vel.x * state.vel.x + state.vel.z * state.vel.z;
    if state.on_ground && !(horizontal_sq > 9.999999747378752E-6) && lane % 4 != 0 {
        state.tick_count += 1;
        return StepResult {
            rest_skip: true,
            applied: Vec3::new(0.0, 0.0, 0.0),
            flags: CollisionFlags::default(),
            on_ground: state.on_ground,
            block_hit: None,
            stuck_in_ground: false,
        };
    }
    let (movement, flags);
    if state.no_physics {
        // `Entity.move` noPhysics branch (`Entity`): teleport, no collision
        // flags, no `getBlockSpeedFactor` tail, and `onGround` left as it was.
        movement = state.vel;
        state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);
        flags = CollisionFlags::default();
    } else {
        let (m, f) = collide_dyn(aabb, state.vel, state.step_height, state.on_ground, getter, &[], None);
        movement = m;
        flags = f;
        // `Entity.move` (`Entity`): a collided movement of at most 1e-7 squared length is not applied
        // (no `setPos`) when the requested movement was longer than that, so a resting item's sub-threshold slide
        // leaves its position where it was while the friction below still runs.
        let requested = state.vel;
        if should_apply_movement(requested, movement) {
            state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);
            *requested_out = Some(requested);
        }
        state.on_ground = flags.on_ground;
        // `Entity.move` → `restituteMovementAfterCollisions` (`Entity`).
        let coll = MoveCollisions::from_move(requested, movement);
        if coll.should_restitute(requested) {
            state.vel = restitute_after_move(state, getter, requested, coll);
        }
        // `Entity.move` tail (`Entity`) before the `ItemEntity.tick`
        // drag multiply (`ItemEntity`).
        state.vel = move_tail_speed_factor(state, getter, state.vel);
    }

    let friction = if state.on_ground {
        fluid::block_friction_dyn(state.pos, getter) * 0.98
    } else {
        0.98
    };
    state.vel = Vec3::new(state.vel.x * friction as f64, state.vel.y * FRICTION_98, state.vel.z * friction as f64);
    if state.on_ground && state.vel.y < 0.0 {
        state.vel.y *= -0.5;
    }
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `ItemEntity.setFluidMovement(multiplier)`: horizontal drag + small upward
/// nudge when sinking slowly.
/// `ItemEntity.setFluidMovement` (ItemEntity): below 0.06 the vertical speed gains the
/// `float` literal `5.0E-4F` (widened), above it nothing.
fn item_fluid_move(state: &mut Kinematics, multiplier: f64) {
    state.vel = Vec3::new(
        state.vel.x * multiplier,
        state.vel.y + if state.vel.y < 0.05999999865889549 { 5.0e-4_f32 as f64 } else { 0.0 },
        state.vel.z * multiplier,
    );
}

/// `ExperienceOrb.setUnderwaterMovement` (ExperienceOrb): `min(y + 5.000000237487257E-4,
/// 0.06)`, a different rule from the item's conditional.
fn orb_underwater_move(state: &mut Kinematics) {
    state.vel = Vec3::new(
        state.vel.x * 0.9900000095367432,
        (state.vel.y + 5.000000237487257E-4).min(0.05999999865889549),
        state.vel.z * 0.9900000095367432,
    );
}

/// `ExperienceOrb.tick` (`ExperienceOrb`): apply the attraction after water/gravity
/// and the lava hop, but before moving. Pure-physics callers can pass `None`.
#[inline(always)]
pub fn step_orb<G: BlockGetter>(state: &mut Kinematics, getter: &G, attraction: Option<Vec3>) -> StepResult {
    step_orb_dyn(state, getter, attraction)
}

/// Non-generic core of [`step_orb`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_orb_dyn(state: &mut Kinematics, getter: &dyn BlockGetter, attraction: Option<Vec3>) -> StepResult {
    let aabb = state.aabb();
    let eye = Vec3::new(state.pos.x, state.pos.y + state.half.y, state.pos.z);
    // Vanilla: `colliding = !level.noCollision(box)`; gravity skipped while
    // stuck (`else if (!colliding) applyGravity()`).
    let colliding = crate::collide::box_collides_dyn(aabb, getter, &[], None);
    if fluid::eye_in_fluid_dyn(aabb, eye, getter, Some(fluid::FluidKind::Water)) {
        orb_underwater_move(state);
    } else if !colliding {
        state.apply_gravity();
    }
    if getter
        .block_state(BlockPos::new(
            state.pos.x.floor() as i32,
            state.pos.y.floor() as i32,
            state.pos.z.floor() as i32,
        ))
        .physics()
        .has_fluid
        && fluid::is_in_lava_dyn(aabb, getter)
    {
        // Lava hop: random horizontal + fixed upward 0.2. The RNG is the
        // server's; use a deterministic stand-in (caller adds randomness).
        state.vel = Vec3::new(state.vel.x, 0.20000000298023224, state.vel.z);
    }
    if let Some(delta) = attraction {
        state.vel = Vec3::new(state.vel.x + delta.x, state.vel.y + delta.y, state.vel.z + delta.z);
    }

    let fall_speed = state.vel.y;
    let (movement, flags) = collide_dyn(aabb, state.vel, state.step_height, state.on_ground, getter, &[], None);
    state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);
    state.on_ground = flags.on_ground;
    // `Entity.move` → `restituteMovementAfterCollisions` (`Entity`):
    // a blocked vertical speed is zeroed before the orb's own landing check.
    let requested = state.vel;
    let coll = MoveCollisions::from_move(requested, movement);
    if coll.should_restitute(requested) {
        state.vel = restitute_after_move(state, getter, requested, coll);
    }
    // `Entity.move` tail (`Entity`) before the `ExperienceOrb`
    // drag multiply.
    state.vel = move_tail_speed_factor(state, getter, state.vel);

    let friction = if state.on_ground {
        fluid::block_friction_dyn(state.pos, getter) * 0.98
    } else {
        0.98
    };
    state.vel = Vec3::new(state.vel.x * friction as f64, state.vel.y * friction as f64, state.vel.z * friction as f64);
    if flags.on_ground && fall_speed < -state.gravity() {
        // `verticalCollisionBelow && fallSpeed < -getGravity()` (`ExperienceOrb`).
        state.vel.y = -fall_speed * 0.4;
    }
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `Entity.isInWater` at a projectile tick's start: the cached `wasTouchingWater`, which the fluid interaction at the end
/// of the previous tick sets (`Entity.updateFluidInteraction`, run by `baseTick`). A projectile that has not stepped yet
/// has no such flag (`wasTouchingWater` is false until its first `baseTick`), so its first tick starts dry.
fn touched_water_at_start(state: &Kinematics, getter: &dyn BlockGetter) -> bool {
    state.tick_count > 0 && fluid::is_in_water_dyn(state.aabb(), getter)
}

/// `AbstractArrow.tick` flight core: stuck check at the current voxel,
/// water inertia before the move, `move`, air inertia + gravity after.
/// Reports `stuck_in_ground` when the arrow embeds this tick.
#[inline(never)]
fn step_arrow(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    // In-block stick check at the START of the tick: if the arrow's position
    // sits inside any collision box of its voxel, it embeds (`vel = 0`).
    // Vanilla tests the feet position (`Entity.position`, bbox bottom); the
    // store keeps the CENTER, so probe `pos - half.y`.
    let feet = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let block_pos = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    // `AbstractArrow.tick` (`AbstractArrow`) runs this check with physics on, stuck or not: the arrow
    // embeds and its velocity is zeroed only when the feet sit inside a collision box. Nothing else clears
    // `inGround` here: `lerpMotion` and `startFalling` do (`AbstractArrow`).
    if !state.no_physics {
        let st = getter.block_state(block_pos);
        // Offset blocks (bamboo / pointed dripstone) collide at their
        // per-column shifted shape, not the ZERO-extracted one: fold the
        // offset delta into the world move.
        let (off_x, off_z) = st.shape_offset_delta(block_pos.x, block_pos.z);
        if !st.physics().is_air && !st.collision_shape().is_empty() {
            for part in st.collision_shape() {
                let world_box = part.moved(block_pos.x as f64 + off_x, block_pos.y as f64, block_pos.z as f64 + off_z);
                if world_box.contains_point(feet) {
                    state.vel = Vec3::ZERO;
                    state.in_ground = true;
                    break;
                }
            }
        }
    }
    // `if (this.isInGround() && physicsEnabled)` (`AbstractArrow`): a no-physics arrow runs the flight branch.
    if state.in_ground && !state.no_physics {
        state.tick_count += 1;
        return StepResult {
            rest_skip: false,
            applied: Vec3::ZERO,
            flags: CollisionFlags::default(),
            on_ground: state.on_ground,
            block_hit: None,
            stuck_in_ground: true,
        };
    }

    if state.no_physics {
        // `Entity.move`'s noPhysics branch teleports by the movement (`Entity`); then `AbstractArrow.tick`
        // runs the same inertia tail as in flight (AbstractArrow): `applyInertia(getWaterInertia())` in
        // water (scaled before the move, so the stored velocity is the scaled one), else `applyInertia(getAirDrag())`.
        // No gravity without physics.
        let movement = state.vel;
        let water_inertia = state.water_inertia_override.unwrap_or(0.6);
        let in_water = touched_water_at_start(state, getter);
        state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);
        state.vel = if in_water { scaled(state.vel, water_inertia as f64) } else { scaled(state.vel, INERTIA_99) };
        state.tick_count += 1;
        return StepResult {
            rest_skip: false,
            applied: movement,
            flags: CollisionFlags::default(),
            on_ground: false,
            block_hit: None,
            stuck_in_ground: false,
        };
    }

    let water_inertia = state.water_inertia_override.unwrap_or(0.6);
    let in_water = touched_water_at_start(state, getter);
    // `AbstractArrow.tick` (AbstractArrow): the move uses the velocity from
    // before the water inertia (`movement`), so the inertia below only changes the stored velocity.

    // Block collision along the segment; an arrow embeds when the ray hits.
    // `AbstractArrow.onHitBlock` (`AbstractArrow`): the arrow
    // stops at the hit point, then backs off `0.05` along the sign of the
    // pre-hit motion so it rests against the face instead of inside the
    // voxel (a stuck arrow whose center is inside the block reads as
    // suffocating/dark on the client).
    let from = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let tentative = Vec3::new(from.x + state.vel.x, from.y + state.vel.y, from.z + state.vel.z);
    // `AbstractArrow.tick`'s `clipIncludingBorder` (`AbstractArrow`).
    let block_hit = crate::clip::clip_including_border_dyn(from, tentative, getter, crate::ShapeMode::Collider, crate::FluidMode::None);
    if let Some(hit) = block_hit {
        if hit.world_border {
            // `Projectile.hitTargetOrDeflectSelf` (`Projectile`):
            // a world-border hit does NOT embed — the border branch deflects
            // when `shouldBounceOnWorldBorder` (`AbstractArrow`,
            // true) and `onHit` never runs the `inGround` write. The arrow
            // rests AT the clip point (`setPos(nextLocation)`,
            // `AbstractArrow`) and keeps its movement for the
            // REVERSE ×0.2 the caller applies.
            state.pos = Vec3::new(
                hit.location.x,
                hit.location.y + state.half.y,
                hit.location.z,
            );
            state.tick_count += 1;
            return StepResult {
            rest_skip: false,
                applied: Vec3::new(
                    state.pos.x - from.x,
                    state.pos.y - state.half.y - from.y,
                    state.pos.z - from.z,
                ),
                flags: CollisionFlags::default(),
                on_ground: state.on_ground,
                block_hit: Some(hit),
                stuck_in_ground: false,
            };
        }
        // Offset along the pre-hit velocity sign (`Math.signum(movement)` per
        // axis, scaled by `0.05000000074505806`). The result is the vanilla
        // rest position (feet convention: `Entity.position` is the bbox
        // bottom); the store keeps the CENTER, so shift up by the half
        // height — otherwise the wire (`feet_pos = center - half.y`) reads
        // 0.25 low and the client renders the stuck arrow inside the block.
        let ox = java_signum(state.vel.x) * 0.05000000074505806;
        let oy = java_signum(state.vel.y) * 0.05000000074505806;
        let oz = java_signum(state.vel.z) * 0.05000000074505806;
        state.pos = Vec3::new(
            hit.location.x - ox,
            hit.location.y - oy + state.half.y,
            hit.location.z - oz,
        );
        state.vel = Vec3::ZERO;
        state.in_ground = true;
        state.tick_count += 1;
        return StepResult {
            rest_skip: false,
            applied: Vec3::new(state.pos.x - from.x, state.pos.y - state.half.y - from.y, state.pos.z - from.z),
            flags: CollisionFlags::default(),
            on_ground: state.on_ground,
            block_hit: Some(hit),
            stuck_in_ground: true,
        };
    }

    // No block on the ray: the arrow moves its whole movement (`stepMoveAndHit` sets the position to the clip's end,
    // `AbstractArrow`). The ray is a point, not the box sweep `collide` runs, so a box corner never stops it.
    let movement = state.vel;
    let flags = CollisionFlags::default();
    state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);

    // `applyInertia(getWaterInertia())` in water (AbstractArrow), else
    // `applyInertia(getAirDrag())`; `isInWater()` is the start-of-tick flag.
    state.vel = if in_water { scaled(state.vel, water_inertia as f64) } else { scaled(state.vel, INERTIA_99) };
    if !state.in_ground {
        state.apply_gravity();
    }
    // `super.tick()` (AbstractArrow) runs `updateFluidInteraction` after the gravity: the caller applies the
    // currents with [`fluid::entity_current_push`] (see the module docs), unless this tick hit a block.
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}
/// `AbstractArrow.shouldFall` (`AbstractArrow`) for a stuck arrow: `noCollision` of the arrow's feet
/// point inflated by 0.06, i.e. no block collision box touches it. The feet are the box bottom; the store keeps the
/// centre, so the point is `pos - half.y`.
#[inline(always)]
pub fn arrow_should_fall<G: BlockGetter>(state: &Kinematics, getter: &G) -> bool {
    arrow_should_fall_dyn(state, getter)
}

/// Non-generic core of [`arrow_should_fall`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn arrow_should_fall_dyn(state: &Kinematics, getter: &dyn BlockGetter) -> bool {
    let feet = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let point = Aabb::new(feet.x, feet.y, feet.z, feet.x, feet.y, feet.z).inflated(0.06, 0.06, 0.06);
    crate::collide::block_collision_boxes_dyn(point, getter).is_empty()
}

/// `AbstractArrow.startFalling` (`AbstractArrow`): clears `inGround` and multiplies the velocity by three
/// `nextFloat() * 0.2F` draws, x then y then z (`Entity.random`). A stuck arrow's velocity is zero in play, so the
/// draws only matter for a velocity set on a stuck arrow.
pub fn arrow_start_falling(state: &mut Kinematics, random: &mut dyn FnMut() -> f32) {
    state.in_ground = false;
    let fx = f64::from(random() * 0.2_f32);
    let fy = f64::from(random() * 0.2_f32);
    let fz = f64::from(random() * 0.2_f32);
    state.vel = Vec3::new(state.vel.x * fx, state.vel.y * fy, state.vel.z * fz);
}

/// `AbstractArrow.tick`'s tail after `stepMoveAndHit` (`AbstractArrow`)
/// for an arrow still flying after its entity hits: `applyInertia(getAirDrag())`
/// (0.99) unless the arrow is in water, then `applyGravity()` (0.05 for arrows,
/// `Kinematics::gravity`). `pos` is the store centre, `half` the kind's half extents.
#[inline(always)]
pub fn arrow_tail_velocity<G: BlockGetter>(pos: Vec3, half: Vec3, vel: Vec3, getter: &G) -> Vec3 {
    arrow_tail_velocity_dyn(pos, half, vel, getter)
}

/// Non-generic core of [`arrow_tail_velocity`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn arrow_tail_velocity_dyn(pos: Vec3, half: Vec3, vel: Vec3, getter: &dyn BlockGetter) -> Vec3 {
    let aabb = Aabb::new(
        pos.x - half.x,
        pos.y - half.y,
        pos.z - half.z,
        pos.x + half.x,
        pos.y + half.y,
        pos.z + half.z,
    );
    let mut v = if fluid::is_in_water_dyn(aabb, getter) { vel } else { scaled(vel, INERTIA_99) };
    v.y -= 0.05;
    v
}

/// `ThrowableProjectile.tick` core with explicit gravity/inertia: gravity,
/// then inertia (`0.8` water / `0.99` air) BEFORE the move; raycast teleport
/// via `setPos` (entity hit resolution is the caller's job — report the
/// block hit so the caller can pick block vs entity by distance).
#[inline(never)]
fn step_throwable(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    gravity: f64,
    water_inertia: f32,
    air_inertia: f32,
    gravity_first: bool,
) -> StepResult {
    // `ThrowableProjectile.tick`: `applyGravity()` then
    // `applyInertia()`, so `v' = (v - g) * inertia`. `LlamaSpit` applies the
    // inertia first (`LlamaSpit.tick`): `v' = v * inertia - g`.
    let inertia = if touched_water_at_start(state, getter) { water_inertia } else { air_inertia };
    let saved = state.gravity_override;
    state.gravity_override = Some(gravity);
    if gravity_first {
        state.apply_gravity();
        state.vel = scaled(state.vel, inertia as f64);
    } else {
        state.vel = scaled(state.vel, inertia as f64);
        state.apply_gravity();
    }
    state.gravity_override = saved;

    // `ThrowableProjectile.tick` clips from `position()` (`Projectile`
    // hit test), the feet at the box bottom. The store keeps the box centre, so
    // the clip origin sits half a box height below it.
    let from = state.pos;
    let half_h = from.y - state.aabb().min_y;
    let from_feet = Vec3::new(from.x, from.y - half_h, from.z);
    let to_feet = Vec3::new(from_feet.x + state.vel.x, from_feet.y + state.vel.y, from_feet.z + state.vel.z);
    // `ThrowableProjectile`'s move clip, `getHitResultOnMoveVector` → `clipIncludingBorder` (`ProjectileUtil`).
    let block_hit = crate::clip::clip_including_border_dyn(from_feet, to_feet, getter, crate::ShapeMode::Collider, crate::FluidMode::None);
    let applied = if let Some(hit) = block_hit {
        Vec3::new(hit.location.x - from_feet.x, hit.location.y - from_feet.y, hit.location.z - from_feet.z)
    } else {
        state.vel
    };
    state.pos = Vec3::new(from.x + applied.x, from.y + applied.y, from.z + applied.z);
    // `updateRotation` (ThrowableProjectile) reads the velocity BEFORE `super.tick()` (ThrowableProjectile),
    // which runs `updateFluidInteraction`. The current is applied by the caller after it faces the projectile.
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied,
        flags: CollisionFlags::default(),
        on_ground: false,
        block_hit,
        stuck_in_ground: false,
    }
}

/// Wind charge (`AbstractWindCharge` over `AbstractHurtingProjectile`):
/// `accel = 0`, inertia `1.0` in both media, NO gravity, raycast teleport.
/// (The generic hurting-projectile formula
/// `vel += dir.normalized * accel; vel *= inertia` reduces to the identity
/// for wind charges; fireballs with nonzero accel stay server-side.)
#[inline(never)]
fn step_wind_charge(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    // `AbstractHurtingProjectile.tick` runs `applyInertia` first (AbstractHurtingProjectile:
    // 72-74): `vel = (vel + vel.normalize() * accel) * inertia`, where the wind charge's inertia is
    // 1.0F (AbstractWindCharge). `Vec3.normalize` returns zero below 9.999999747378752E-6.
    if state.acceleration_power != 0.0 {
        let v = state.vel;
        let dist = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
        let dir = if dist < 9.999999747378752E-6 {
            Vec3::ZERO
        } else {
            Vec3::new(v.x / dist, v.y / dist, v.z / dist)
        };
        let a = state.acceleration_power;
        state.vel = Vec3::new(v.x + dir.x * a, v.y + dir.y * a, v.z + dir.z * a);
    }
    let from = state.pos;
    let to = Vec3::new(from.x + state.vel.x, from.y + state.vel.y, from.z + state.vel.z);
    // `AbstractHurtingProjectile` clips with `getHitResultOnMoveVector` too (`ProjectileUtil`).
    let block_hit = crate::clip::clip_including_border_dyn(from, to, getter, crate::ShapeMode::Collider, crate::FluidMode::None);
    let applied = if let Some(hit) = block_hit {
        Vec3::new(hit.location.x - from.x, hit.location.y - from.y, hit.location.z - from.z)
    } else {
        state.vel
    };
    state.pos = Vec3::new(from.x + applied.x, from.y + applied.y, from.z + applied.z);
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied,
        flags: CollisionFlags::default(),
        on_ground: false,
        block_hit,
        stuck_in_ground: false,
    }
}

/// `PrimedTnt.tick` core: gravity, `move`, `0.98` drag, grounded
/// `(0.7, -0.5, 0.7)` bounce.
#[inline(never)]
fn step_tnt(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    state.apply_gravity();
    let aabb = state.aabb();
    let (movement, flags) = collide_dyn(aabb, state.vel, state.step_height, state.on_ground, getter, &[], None);
    state.pos = Vec3::new(state.pos.x + movement.x, state.pos.y + movement.y, state.pos.z + movement.z);
    state.on_ground = flags.on_ground;
    // `Entity.move` → `restituteMovementAfterCollisions` (`Entity`).
    let requested = state.vel;
    let coll = MoveCollisions::from_move(requested, movement);
    if coll.should_restitute(requested) {
        state.vel = restitute_after_move(state, getter, requested, coll);
    }
    // `Entity.move` tail (`Entity`) before the `PrimedTnt.tick`
    // `0.98` drag.
    state.vel = move_tail_speed_factor(state, getter, state.vel);
    state.vel = scaled(state.vel, FRICTION_98);
    if state.on_ground {
        state.vel = Vec3::new(state.vel.x * 0.7, state.vel.y * -0.5, state.vel.z * 0.7);
    }
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `LivingEntity.computeModifiedFriction` (`LivingEntity`,
/// 26.2): `Mth.clamp(1.0F - (1.0F - friction) * modifier, 0.0F, 1.0F)` in
/// f32, exactly the vanilla `float` math (including its rounding — at
/// `modifier = 1.0` the result is not always bit-identical to `friction`).
#[inline]
pub fn compute_modified_friction(friction: f32, modifier: f32) -> f32 {
    (1.0 - (1.0 - friction) * modifier).clamp(0.0, 1.0)
}

/// `LivingEntity.getFrictionInfluencedSpeed` (`LivingEntity`)
/// + `getFlyingSpeed`: the scale `moveRelative` applies to
/// the `travel` input vector `(xxa, yya, zza)`.
///
/// * ground: `0.21600002F / (blockFriction³)` above the `0.6` gate (the
///   constant is `0.6F³` in vanilla `float` math — stone friction returns
///   `getSpeed()` unchanged), plain `getSpeed()` at or below it (soil,
///   soul sand, …);
/// * air: `getFlyingSpeed()` — `getSpeed() * 0.1` only for a
///   player-controlled mob, otherwise the constant `0.02F`. The raw
///   movement speed must never be the air input: `AbstractCubeMob`
///   scales `MOVEMENT_SPEED` by size (`AbstractCubeMob`,
///   `0.2F + 0.1F * size`), so a size-4 cube's `0.6` would otherwise make
///   it accelerate to several blocks per tick mid-fall and fly off ledges.
#[inline]
pub fn friction_influenced_speed(on_ground: bool, block_friction: f32, speed: f32, player_controlled: bool) -> f32 {
    if on_ground {
        // Java widens `blockFriction > 0.6` to double (`0.6` is a double
        // literal in `LivingEntity`).
        if f64::from(block_friction) > 0.6 {
            speed * (0.21600002f32 / (block_friction * block_friction * block_friction))
        } else {
            speed
        }
    } else if player_controlled {
        speed * 0.1
    } else {
        0.02
    }
}

/// `LivingEntity.travelInAir` physics core (`LivingEntity`,
/// 26.2), the step `LivingEntity.travel` takes for a non-swimming,
/// non-elytra entity: friction is the below-block's `getFriction()` while
/// grounded (`getBlockPosBelowThatAffectsMyMovement` = `getOnPos(0.500001F)`),
/// else `1.0`; the `move` runs first against the current velocity, then
/// gravity is applied to the *moved* Y and the velocity is rescaled by
/// `blockFriction * airDrag` (horizontal) / `verticalDrag` (vertical), where
/// `airDrag = computeModifiedFriction(0.91F, air_drag_modifier)` and
/// `verticalDrag = computeModifiedFriction(0.98F, air_drag_modifier)` are the
/// non-omnidirectional branches. The AI input
/// (`Entity.moveRelative`, `xxa`/`zza`) is applied by the caller before this
/// step; a mob with no goals has zero input and only falls.
///
/// `friction_modifier` / `air_drag_modifier` are the 26.2
/// `Attributes.FRICTION_MODIFIER` / `Attributes.AIR_DRAG_MODIFIER` values
/// (`Attributes`; default `1.0`), passed as `float`
/// exactly like vanilla's `(float)getAttributeValue(...)` cast.
/// `LivingEntity.travelInAir`'s `setDeltaMovement(movement.x * friction,
/// movementY * verticalFriction, movement.z * friction)`
/// (`LivingEntity`; `movementY = movement.y - gravity` at
/// ): the post-travel delta `Entity.move` then consumes — the
/// `currentMovement` of `restituteMovementAfterCollisions` (`Entity`)
/// and the `movement` argument of `move`. `intent` is the pre-tail velocity
/// (the caller's `moveRelative`-accelerated intent).
pub fn travel_tail_delta(intent: Vec3, gravity: f64, friction: f32, vertical_friction: f32) -> Vec3 {
    Vec3::new(
        intent.x * friction as f64,
        (intent.y - gravity) * vertical_friction as f64,
        intent.z * friction as f64,
    )
}

#[inline(always)]
pub fn step_living<G: BlockGetter>(state: &mut Kinematics, getter: &G) -> StepResult {
    step_living_dyn(state, getter)
}

#[inline(always)]
pub fn step_living_dyn(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    step_living_full_dyn(state, getter, false, 1.0, 1.0, false)
}

/// [`step_living`] with the strider's `canStandOnFluid(LAVA)` flag
/// (`Strider`) threaded into the movement
/// `EntityCollisionContext`: while true, a lava **source** block
/// contributes `LiquidBlock`'s half-block standing shape
/// (`LiquidBlock` + `EntityCollisionContext.canStandOnFluid`,
/// `EntityCollisionContext`) instead of no collision at all.
/// Only the strider passes `true`; every other mob keeps plain
/// [`step_living`].
///
/// `omnidirectional_air_mover` is `LivingEntity.omnidirectionalAirMover()`
/// (`Bee`, `Parrot`, `SulfurCube`): it picks the
/// vertical drag, `airDrag` (0.91) instead of `0.98`
/// (`LivingEntity`).
#[inline(always)]
pub fn step_living_with<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    can_stand_on_lava: bool,
    friction_modifier: f32,
    air_drag_modifier: f32,
) -> StepResult {
    step_living_full_dyn(state, getter, can_stand_on_lava, friction_modifier, air_drag_modifier, false)
}

/// [`step_living_with`] plus the `omnidirectionalAirMover()` flag.
#[inline(always)]
pub fn step_living_full<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    can_stand_on_lava: bool,
    friction_modifier: f32,
    air_drag_modifier: f32,
    omnidirectional_air_mover: bool,
) -> StepResult {
    step_living_full_dyn(state, getter, can_stand_on_lava, friction_modifier, air_drag_modifier, omnidirectional_air_mover)
}

/// Non-generic core of [`step_living_full`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_living_full_dyn(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    can_stand_on_lava: bool,
    friction_modifier: f32,
    air_drag_modifier: f32,
    omnidirectional_air_mover: bool,
) -> StepResult {
    // `LivingEntity.aiStep` (`LivingEntity`, 26.3) runs before `travel` for every
    // non-player living entity: a horizontal or vertical velocity below 0.003 is zeroed first, so a
    // slow slide stops instead of creeping (an armor stand's slide stopped at 0.0018 in the oracle).
    if state.vel.x.abs() < 0.003 {
        state.vel.x = 0.0;
    }
    if state.vel.z.abs() < 0.003 {
        state.vel.z = 0.0;
    }
    if state.vel.y.abs() < 0.003 {
        state.vel.y = 0.0;
    }
    let feet = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let zero_xz = state.vel.x == 0.0 && state.vel.z == 0.0;
    // `computeModifiedFriction(getFriction(), FRICTION_MODIFIER)` while
    // grounded (`LivingEntity`). Unused when horizontal velocity is zero.
    let block_friction = if state.on_ground && !zero_xz {
        compute_modified_friction(
            getter
                .block_state(crate::fluid::on_pos(feet, 0.500_001))
                .physics()
                .friction,
            friction_modifier,
        )
    } else {
        1.0
    };
    let air_drag = compute_modified_friction(0.91, air_drag_modifier);
    let friction = block_friction * air_drag;
    let aabb = state.aabb();
    let ctx = crate::collide::EntityCtx {
        entity_bottom: feet.y,
        descending: false,
        can_walk_on_powder_snow: false,
        fall_distance: 0.0,
        can_stand_on_lava,
    };
    let (movement, flags) = collide_dyn(
        aabb,
        state.vel,
        state.step_height,
        state.on_ground,
        getter,
        &[],
        Some(ctx),
    );
    state.pos = Vec3::new(
        state.pos.x + movement.x,
        state.pos.y + movement.y,
        state.pos.z + movement.z,
    );
    state.on_ground = flags.on_ground;
    // `Entity.move` tail (`Entity`): the horizontal delta
    // scales by `getBlockSpeedFactor` before the travel drag below
    // (`LivingEntity`); `applied` keeps the moved distance.
    // Skip the two block lookups when horizontal movement is already zero.
    let mv = if movement.x == 0.0 && movement.z == 0.0 {
        movement
    } else {
        move_tail_speed_factor(state, getter, movement)
    };
    // `movementY -= getEffectiveGravity()` (server-side branch).
    let movement_y = movement.y - state.gravity();
    // The float drag promotes to double exactly like vanilla's
    // `movementY * verticalFriction` (`LivingEntity`).
    // `verticalFriction = omnidirectionalAirMover() ? airDrag : computeModifiedFriction(0.98, …)`
    // (`LivingEntity`).
    let vertical_drag = if omnidirectional_air_mover {
        air_drag
    } else {
        compute_modified_friction(0.98, air_drag_modifier)
    };
    state.vel = Vec3::new(
        mv.x * friction as f64,
        movement_y * vertical_drag as f64,
        mv.z * friction as f64,
    );
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `Entity.move(MoverType.SELF, getDeltaMovement())` with no gravity and no drag: the
/// body of `Squid.travel` (`Squid`). The collision slide (`Entity.move`,
/// `Entity`), then `restituteMovementAfterCollisions` (`Entity`)
/// when the move collided, then the block speed factor (`Entity`). The
/// velocity stays the requested delta (bounced), so the caller's motion carries over.
#[inline(always)]
pub fn step_self_move<G: BlockGetter>(state: &mut Kinematics, getter: &G) -> StepResult {
    step_self_move_dyn(state, getter)
}

/// Non-generic core of [`step_self_move`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_self_move_dyn(state: &mut Kinematics, getter: &dyn BlockGetter) -> StepResult {
    let delta = state.vel;
    let feet = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let aabb = state.aabb();
    let ctx = crate::collide::EntityCtx {
        entity_bottom: feet.y,
        descending: false,
        can_walk_on_powder_snow: false,
        fall_distance: 0.0,
        can_stand_on_lava: false,
    };
    let (movement, flags) = collide_dyn(
        aabb,
        delta,
        state.step_height,
        state.on_ground,
        getter,
        &[],
        Some(ctx),
    );
    state.pos = Vec3::new(
        state.pos.x + movement.x,
        state.pos.y + movement.y,
        state.pos.z + movement.z,
    );
    state.on_ground = flags.on_ground;
    let coll = MoveCollisions::from_move(delta, movement);
    let mut vel = delta;
    if coll.should_restitute(delta) {
        // `restituteMovementAfterCollisions(effectState, xCollision, zCollision, movement)`:
        // `currentMovement` is the delta, `movement` the clipped move (`Entity`).
        let inp = BounceInput {
            suppressing_bounce: false,
            entity_bounciness: 0.0,
            gravity: state.gravity(),
            air_drag: FRICTION_98,
            effect_block_restitution: fluid::block_bounce_restitution_dyn(feet, getter),
            is_living: true,
            effect_block_suppresses: false,
        };
        vel = restitute_movement_after_collisions(&inp, delta, movement, coll).0;
    }
    state.vel = move_tail_speed_factor(state, getter, vel);
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `LivingEntity.travelFlying`'s `move(MoverType.SELF, delta)` + drag tail
/// (`LivingEntity`): the plain `Entity.move` slide (with the
/// living step-up) and *no* gravity or block-friction tail, then
/// `delta = applied.scale(drag)` — `0.91` in air, `0.8` in water, `0.5` in
/// lava. `Phantom.travel` (`Phantom`) drives it with
/// `speed = 0.2F` and a zero input (the phantom's motion comes entirely from
/// its move control).
#[inline(always)]
pub fn step_flying<G: BlockGetter>(state: &mut Kinematics, getter: &G, drag: f64) -> StepResult {
    step_flying_dyn(state, getter, drag)
}

/// Non-generic core of [`step_flying`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_flying_dyn(state: &mut Kinematics, getter: &dyn BlockGetter, drag: f64) -> StepResult {
    let feet = Vec3::new(state.pos.x, state.pos.y - state.half.y, state.pos.z);
    let aabb = state.aabb();
    let ctx = crate::collide::EntityCtx {
        entity_bottom: feet.y,
        descending: false,
        can_walk_on_powder_snow: false,
        fall_distance: 0.0,
        can_stand_on_lava: false,
    };
    let (movement, flags) = collide_dyn(
        aabb,
        state.vel,
        state.step_height,
        state.on_ground,
        getter,
        &[],
        Some(ctx),
    );
    state.pos = Vec3::new(
        state.pos.x + movement.x,
        state.pos.y + movement.y,
        state.pos.z + movement.z,
    );
    state.on_ground = flags.on_ground;
    // `Entity.move` tail (`Entity`) scales the delta before the
    // flying drag (`LivingEntity.travelFlying`).
    state.vel = scaled(move_tail_speed_factor(state, getter, movement), drag);
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// Rail-less minecart (`AbstractMinecart.comeOffTrack`): clamp horizontal to
/// `max_speed`, grounded `* 0.5` pre-move, `move`, airborne `* 0.95`
/// post-move. Gravity must already be applied by the caller.
#[inline(always)]
pub fn step_minecart_off_rail<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    max_speed: f64,
) -> StepResult {
    step_minecart_off_rail_dyn(state, getter, max_speed)
}

/// Non-generic core of [`step_minecart_off_rail`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn step_minecart_off_rail_dyn(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    max_speed: f64,
) -> StepResult {
    state.vel = Vec3::new(
        state.vel.x.clamp(-max_speed, max_speed),
        state.vel.y,
        state.vel.z.clamp(-max_speed, max_speed),
    );
    if state.on_ground {
        state.vel = scaled(state.vel, 0.5);
    }
    let aabb = state.aabb();
    let (movement, flags) = collide_dyn(aabb, state.vel, state.step_height, state.on_ground, getter, &[], None);
    // `Entity.move` (`Entity`): the position is feet, so the new Y is
    // `oldFeetY + movement.y` in `f64` — adding the movement to the store
    // centre instead loses a ulp whenever centre and feet sit in different
    // binades (a cart falling from `y = 64.0` reads `63.959999999999994`
    // centre-based, `63.96` feet-based), and `move` returns the *actual*
    // displacement `new - old` per axis (feet-based for Y), which is what
    // the fall-distance accumulation reads. X/Z are centre-based in both.
    let applied = if should_apply_movement(state.vel, movement) {
        let old_pos = state.pos;
        let old_feet_y = old_pos.y - state.half.y;
        let new_feet_y = old_feet_y + movement.y;
        state.pos = Vec3::new(old_pos.x + movement.x, new_feet_y + state.half.y, old_pos.z + movement.z);
        Vec3::new(state.pos.x - old_pos.x, new_feet_y - old_feet_y, state.pos.z - old_pos.z)
    } else {
        Vec3::ZERO
    };
    state.on_ground = flags.on_ground;
    // `Entity.move` tail (`Entity`) before the airborne `0.95`
    // drag (`AbstractMinecart.comeOffTrack`).
    state.vel = move_tail_speed_factor(state, getter, state.vel);
    if !state.on_ground {
        state.vel = scaled(state.vel, 0.95);
    }
    state.tick_count += 1;
    StepResult {
        rest_skip: false,
        applied,
        flags,
        on_ground: state.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `Entity.move` suppresses a tiny slide after a significant collision,
/// not an unobstructed tiny request. Restitution still uses the clipped delta.
#[inline]
pub fn should_apply_movement(requested: Vec3, clipped: Vec3) -> bool {
    let len = clipped.x * clipped.x + clipped.y * clipped.y + clipped.z * clipped.z;
    len > 1.0E-7 || requested.x * requested.x + requested.y * requested.y + requested.z * requested.z - len < 1.0E-7
}

#[inline]
fn scaled(v: Vec3, s: f64) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

/// `Entity.restituteMovementAfterCollisions` (`Entity`) for the
/// move-driven kinds with bounciness 0 (TNT, item entities; `getAirDrag()`
/// 0.98F). A vertical clip below restitution 0 zeroes Y, so the on-ground
/// `* -0.5` bounce acts on 0 instead of the pre-collision speed.
fn restitute_after_move(state: &Kinematics, getter: &dyn BlockGetter, requested: Vec3, coll: MoveCollisions) -> Vec3 {
    let inp = BounceInput {
        suppressing_bounce: false,
        entity_bounciness: 0.0,
        gravity: state.gravity(),
        air_drag: FRICTION_98,
        effect_block_restitution: fluid::block_bounce_restitution_dyn(state.pos, getter),
        is_living: false,
        effect_block_suppresses: false,
    };
    restitute_movement_after_collisions(&inp, requested, requested, coll).0
}

/// `Math.signum(double)`: `±1.0` for non-zero values and the zero itself for `±0.0`.
/// Rust's `f64::signum` returns `-1.0` for `-0.0`, which turns a zero velocity into a back-off.
fn java_signum(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        v
    }
}

/// `LivingEntity.travelInWater` (`LivingEntity`), reached from `travelInFluid` for a body
/// in water that is not standing on it (`shouldTravelInFluid`). The order: the water-walker
/// blend of `slowDown` and the acceleration `speed`, `moveRelative(speed, input)` (`Entity.moveRelative` →
/// `getInputVector`), `move(SELF, delta)` (no gravity, no drag), the climbable push-up on a horizontal collision, the
/// `(slowDown, 0.8, slowDown)` drag, `getFluidFallingAdjustedMovement` and `jumpOutOfFluid`.
/// `is_falling` and `old_y` are read at the start of `travelInFluid`, before the input is added.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn step_travel_in_water<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    input: Vec3,
    speed: f32,
    y_rot: f32,
    water_efficiency: f32,
    on_ground: bool,
    slow_down: f32,
    climbable: bool,
    base_gravity: f64,
    is_falling: bool,
    old_y: f64,
) -> StepResult {
    step_travel_in_water_dyn(
        state,
        getter,
        input,
        speed,
        y_rot,
        water_efficiency,
        on_ground,
        slow_down,
        climbable,
        base_gravity,
        is_falling,
        old_y,
    )
}

/// Non-generic core of [`step_travel_in_water`], compiled once inside `libmc_physics.rlib`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn step_travel_in_water_dyn(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    input: Vec3,
    speed: f32,
    y_rot: f32,
    water_efficiency: f32,
    on_ground: bool,
    slow_down: f32,
    climbable: bool,
    base_gravity: f64,
    is_falling: bool,
    old_y: f64,
) -> StepResult {
    // `waterWalker` (`LivingEntity`): halved off the ground, then it blends slowDown and speed.
    let mut ww = water_efficiency;
    if !on_ground {
        ww *= 0.5;
    }
    let mut slow = slow_down;
    let mut move_speed = 0.02f32;
    if ww > 0.0 {
        slow += (0.546_000_06_f32 - slow) * ww;
        move_speed += (speed - move_speed) * ww;
    }
    // `moveRelative(speed, input)` → `getInputVector(input, speed, yRot)`.
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr >= 1.0e-7 {
        let scaled = if len_sqr > 1.0 {
            let len = len_sqr.sqrt();
            Vec3::new(input.x / len, input.y / len, input.z / len)
        } else {
            input
        };
        let (sx, sy, sz) = (
            scaled.x * move_speed as f64,
            scaled.y * move_speed as f64,
            scaled.z * move_speed as f64,
        );
        // `Entity.getInputVector` (`Entity`): `Mth.sin`/`Mth.cos` of the float product `yRot * 0.017453292F`.
        let rad = y_rot * 0.017_453_292_f32;
        let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
        state.vel.x += sx * cos - sz * sin;
        state.vel.y += sy;
        state.vel.z += sz * cos + sx * sin;
    }
    // `move(MoverType.SELF, getDeltaMovement())` (`LivingEntity`).
    let r = step_self_move_dyn(state, getter);
    let mut mv = state.vel;
    if r.flags.horizontal && climbable {
        mv.y = 0.2;
    }
    // `movement.multiply(slowDown, 0.800000011920929, slowDown)`.
    mv = Vec3::new(mv.x * slow as f64, mv.y * 0.800_000_011_920_929, mv.z * slow as f64);
    // `getFluidFallingAdjustedMovement`, not sprinting.
    state.vel = if base_gravity != 0.0 {
        let yd = if is_falling && (mv.y - 0.005).abs() >= 0.003 && (mv.y - base_gravity / 16.0).abs() < 0.003 {
            -0.003
        } else {
            mv.y - base_gravity / 16.0
        };
        Vec3::new(mv.x, yd, mv.z)
    } else {
        mv
    };
    // `jumpOutOfFluid`: a horizontal hit against a free cell above the step gives `0.3` up.
    let v = state.vel;
    let up = v.y + 0.6000000238418579 - state.pos.y + old_y;
    if r.flags.horizontal && is_free(state, getter, v.x, up, v.z) {
        state.vel = Vec3::new(v.x, 0.300_000_011_920_928_96, v.z);
    }
    StepResult {
        rest_skip: false,
        applied: r.applied,
        flags: r.flags,
        on_ground: r.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `LivingEntity.isFree(dx, dy, dz)`: the body moved by the offset collides with no block. Approximated by the
/// collision sweep along the offset: no reduction means no block in the way.
fn is_free(state: &Kinematics, getter: &dyn BlockGetter, dx: f64, dy: f64, dz: f64) -> bool {
    let delta = Vec3::new(dx, dy, dz);
    let (m, _) = collide_dyn(state.aabb(), delta, 0.0, false, getter, &[], None);
    (m.x - dx).abs() < 1.0e-9 && (m.y - dy).abs() < 1.0e-9 && (m.z - dz).abs() < 1.0e-9
}

/// `LivingEntity.travelInLava` (`LivingEntity`), reached from `travelInFluid` for a body in lava that is
/// not standing on it (`shouldTravelInFluid`) and not in water. `moveRelative(0.02F, input)`, then
/// `move(SELF, delta)`; in a shallow lava (`isInShallowFluid(LAVA)`) the horizontal drag is `0.5` and the vertical `0.8`
/// and the falling adjustment applies, otherwise the whole delta is halved; then `-baseGravity / 4` and `jumpOutOfFluid`.
/// Unlike the water step there is no water-walker blend and no climbable push-up.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn step_travel_in_lava<G: BlockGetter>(
    state: &mut Kinematics,
    getter: &G,
    input: Vec3,
    y_rot: f32,
    shallow: bool,
    base_gravity: f64,
    is_falling: bool,
    old_y: f64,
) -> StepResult {
    step_travel_in_lava_dyn(state, getter, input, y_rot, shallow, base_gravity, is_falling, old_y)
}

/// Non-generic core of [`step_travel_in_lava`], compiled once inside `libmc_physics.rlib`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn step_travel_in_lava_dyn(
    state: &mut Kinematics,
    getter: &dyn BlockGetter,
    input: Vec3,
    y_rot: f32,
    shallow: bool,
    base_gravity: f64,
    is_falling: bool,
    old_y: f64,
) -> StepResult {
    // `moveRelative(0.02F, input)` → `getInputVector(input, 0.02F, yRot)`.
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr >= 1.0e-7 {
        let scaled = if len_sqr > 1.0 {
            let len = len_sqr.sqrt();
            Vec3::new(input.x / len, input.y / len, input.z / len)
        } else {
            input
        };
        let speed = 0.02f64;
        let (sx, sy, sz) = (scaled.x * speed, scaled.y * speed, scaled.z * speed);
        // `Entity.getInputVector` (`Entity`): `Mth.sin`/`Mth.cos` of the float product `yRot * 0.017453292F`.
        let rad = y_rot * 0.017_453_292_f32;
        let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
        state.vel.x += sx * cos - sz * sin;
        state.vel.y += sy;
        state.vel.z += sz * cos + sx * sin;
    }
    // `move(MoverType.SELF, getDeltaMovement())` (`LivingEntity`).
    let r = step_self_move_dyn(state, getter);
    let mut v = state.vel;
    if shallow {
        // `multiply(0.5, 0.800000011920929, 0.5)` then `getFluidFallingAdjustedMovement`, not sprinting.
        v = Vec3::new(v.x * 0.5, v.y * 0.800_000_011_920_929, v.z * 0.5);
        v = fluid_falling_adjusted(v, base_gravity, is_falling);
    } else {
        // `scale(0.5)`.
        v = Vec3::new(v.x * 0.5, v.y * 0.5, v.z * 0.5);
    }
    if base_gravity != 0.0 {
        // `add(0.0, -baseGravity / 4.0, 0.0)`.
        v.y += -base_gravity / 4.0;
    }
    state.vel = v;
    // `jumpOutOfFluid`.
    let up = v.y + 0.6000000238418579 - state.pos.y + old_y;
    if r.flags.horizontal && is_free(state, getter, v.x, up, v.z) {
        state.vel = Vec3::new(v.x, 0.300_000_011_920_928_96, v.z);
    }
    StepResult {
        rest_skip: false,
        applied: r.applied,
        flags: r.flags,
        on_ground: r.on_ground,
        block_hit: None,
        stuck_in_ground: false,
    }
}

/// `LivingEntity.getFluidFallingAdjustedMovement` (`LivingEntity`) for a body that is not sprinting: a
/// falling body near the terminal fluid drop sinks at `-0.003`, otherwise the vertical is `y - baseGravity / 16`.
fn fluid_falling_adjusted(movement: Vec3, base_gravity: f64, is_falling: bool) -> Vec3 {
    if base_gravity == 0.0 {
        return movement;
    }
    let yd = if is_falling && (movement.y - 0.005).abs() >= 0.003 && (movement.y - base_gravity / 16.0).abs() < 0.003 {
        -0.003
    } else {
        movement.y - base_gravity / 16.0
    };
    Vec3::new(movement.x, yd, movement.z)
}

// ---------------------------------------------------------------------------
// `Entity.move` itself
// ---------------------------------------------------------------------------

/// The per-entity state `Entity.move` (`Entity`) reads and
/// writes, so one move can be stepped on its own. Position is feet-centred
/// (vanilla `Entity.position()`); the box is [`Kinematics::aabb`]'s.
///
/// This mirrors the server path exactly: `AUTHORITATIVE_SIDE` and a
/// non-local-authoritative passenger list make `isLocalInstanceAuthoritative`
/// and `canSimulateMovement` both true (`Entity`). What it does
/// NOT reproduce is entity-type behaviour `move` delegates to: the player's
/// sneak `maybeBackOffFromEdge` (`Entity`), `recordMovement`'s
/// interpolation for piston/shulker movers, `applyMovementEmissionAndPlaySound`
/// (sounds, step game events — no observable state), and `Block.fallOn`'s
/// damage/trample side effects (velocity is never touched by them).
#[derive(Clone, Debug)]
pub struct EntityMove {
    /// Entity centre position at feet height (vanilla `position()`).
    pub pos: Vec3,
    /// `getDeltaMovement()`: restitution and the block speed factor read and
    /// write it; it is not the move's `delta` argument.
    pub vel: Vec3,
    /// Half extents of the bounding box around `pos` (`EntityDimensions`).
    pub half: Vec3,
    /// `maxUpStep()` (`LivingEntity`'s STEP_HEIGHT attribute; 0 otherwise).
    pub step_height: f32,
    /// `onGround()`.
    pub on_ground: bool,
    /// `horizontalCollision` (`Mth.equal` on each horizontal axis).
    pub horizontal_collision: bool,
    /// `verticalCollision` (exact `delta.y != movement.y`).
    pub vertical_collision: bool,
    /// `verticalCollisionBelow` (`verticalCollision && delta.y < 0`).
    pub vertical_collision_below: bool,
    /// `minorHorizontalCollision` (`Entity`; every type here
    /// reports `isHorizontalCollisionMinor` = false, `Entity`).
    pub minor_horizontal_collision: bool,
    /// `stuckSpeedMultiplier` — the leftover block-entanglement of
    /// `makeStuckInBlock` (`Entity`); zero unless a caller set it.
    pub stuck_speed: Vec3,
    /// `fallDistance`: accumulated by `checkFallDamage` (`Entity`),
    /// reset on landing or on a `FALLDAMAGE_RESETTING` clip hit.
    pub fall_distance: f64,
    /// `wasTouchingWater`: gates fall-distance accumulation
    /// (`Entity`).
    pub in_water: bool,
    /// `isDescending()` — the shift-key flag the entity collision context
    /// reads (`EntityCollisionContext`); scaffolding/powder snow.
    pub descending: bool,
    /// `isSuppressingBounce()` (`Entity`): same shift flag.
    pub suppressing_bounce: bool,
    /// `getEntityBounciness()` — `Attributes.BOUNCINESS` on living entities,
    /// `0.0` on the rest (`Entity`).
    pub entity_bounciness: f64,
    /// `getEffectiveGravity()` — `Attributes.GRAVITY` (0.08) on living
    /// entities, the entity's `getDefaultGravity` otherwise (item/boat 0.04,
    /// firework 0.0).
    pub gravity: f64,
    /// `getAirDrag()` (`Entity`): `0.98F` everywhere except
    /// boats (`1.0F`, `AbstractBoat`) and the living modifier.
    pub air_drag: f64,
    /// `is_living` for `getBlockBounciness`' `* 0.8F` (`Entity`).
    pub is_living: bool,
    /// `noPhysics` — `Entity.move`'s teleport branch (`Entity`).
    pub no_physics: bool,
    /// `canStandOnFluid`-style flag for `EntityCtx` (lava-walkers only).
    pub can_stand_on_lava: bool,
    /// `mainSupportingBlockPos`, kept by `checkSupportingBlock`
    /// (`Entity`) and read by `getOnPos`.
    pub main_support: Option<BlockPos>,
    /// `onGroundNoBlocks` (`Entity`).
    pub on_ground_no_blocks: bool,
    /// `syncPosition`, set by a bounce (`Entity`).
    pub sync_position: bool,
}

impl EntityMove {
    /// `EntityDimensions.makeBoundingBox` (`Entity`): the box
    /// centred on x/z at `pos`, from `pos.y` to `pos.y + height` (feet-based,
    /// unlike [`Kinematics::aabb`]'s centre convention).
    fn aabb(&self) -> Aabb {
        Aabb::new(
            self.pos.x - self.half.x,
            self.pos.y,
            self.pos.z - self.half.z,
            self.pos.x + self.half.x,
            self.pos.y + self.half.y * 2.0,
            self.pos.z + self.half.z,
        )
    }
}

/// `Entity.getOnPos(offset)` (`Entity`): the tracked
/// `mainSupportingBlockPos` when present — kept for `offset <= 1.0E-5`, and
/// for `offset <= 0.5` while it is a fence, wall or fence gate — otherwise the
/// supporting pos' y is snapped to `floor(position.y - offset)`.
fn entity_on_pos(st: &EntityMove, offset: f32, getter: &dyn BlockGetter) -> BlockPos {
    if let Some(on_pos) = st.main_support {
        if offset <= 1.0E-5 {
            return on_pos;
        }
        let below = getter.block_state(on_pos);
        let id = below.block();
        // `Entity.getOnPos` (`Entity`): a fence keeps its support up to offset 0.5; walls and fence
        // gates (`instanceof FenceGateBlock`) keep it at every offset.
        let fence_like = (offset <= 0.5 && mc_data::tags::block_contains("fences", id.0))
            || mc_data::tags::block_contains("walls", id.0)
            || mc_data::tags::block_contains("fence_gates", id.0);
        if fence_like {
            return on_pos;
        }
        return BlockPos::new(on_pos.x, (st.pos.y - offset as f64).floor() as i32, on_pos.z);
    }
    fluid::on_pos(st.pos, offset)
}

/// `Entity.getBlockSpeedFactor` (`Entity`) with the
/// supporting-block-aware `getBlockPosBelowThatAffectsMyMovement`
/// (`Entity`).
fn entity_block_speed_factor(st: &EntityMove, getter: &dyn BlockGetter) -> f32 {
    let feet_pos = BlockPos::new(
        st.pos.x.floor() as i32,
        st.pos.y.floor() as i32,
        st.pos.z.floor() as i32,
    );
    let here = getter.block_state(feet_pos);
    let here_f = here.physics().speed_factor;
    let name = here.block().name();
    if name == "minecraft:water" || name == "minecraft:bubble_column" {
        return here_f;
    }
    if here_f == 1.0 {
        getter.block_state(entity_on_pos(st, 0.500_001, getter)).physics().speed_factor
    } else {
        here_f
    }
}

/// `Entity.checkSupportingBlock` (`Entity`): refresh
/// `main_support`/`on_ground_no_blocks` from a `findSupportingBlock` scan of
/// the slab under the feet — retried back under the pre-move position when
/// nothing supports the moved one.
fn check_supporting_block(st: &mut EntityMove, on_ground: bool, movement: Option<Vec3>, getter: &dyn BlockGetter) {
    if on_ground {
        let bb = st.aabb();
        let test_area = Aabb::new(bb.min_x, bb.min_y - 1.0E-6, bb.min_z, bb.max_x, bb.min_y, bb.max_z);
        let ctx = Some(crate::collide::EntityCtx::moving(st.pos.y, st.descending));
        let mut supporting = crate::collide::find_supporting_block_dyn(test_area, st.pos, getter, ctx);
        if supporting.is_some() || st.on_ground_no_blocks {
            st.main_support = supporting;
        } else if let Some(m) = movement {
            let moved_back = Aabb::new(
                test_area.min_x - m.x,
                test_area.min_y,
                test_area.min_z - m.z,
                test_area.max_x - m.x,
                test_area.max_y,
                test_area.max_z - m.z,
            );
            supporting = crate::collide::find_supporting_block_dyn(moved_back, st.pos, getter, ctx);
            st.main_support = supporting;
        }
        st.on_ground_no_blocks = supporting.is_none();
    } else {
        st.on_ground_no_blocks = false;
        st.main_support = None;
    }
}

/// `HoneyBlock.isSlidingDown` (HoneyBlock) on the entity's post-move state.
fn honey_is_sliding_down(st: &EntityMove, pos: BlockPos) -> bool {
    if st.on_ground {
        return false;
    }
    if st.pos.y > f64::from(pos.y) + 0.9375 - 1.0E-7 {
        return false;
    }
    // `getOldDeltaY(deltaMovement.y) >= -0.08`, with `getOldDeltaY(d) = d / 0.98 + 0.08` (HoneyBlock).
    if st.vel.y / 0.9800000190734863 + 0.08 >= -0.08 {
        return false;
    }
    let dx = (f64::from(pos.x) + 0.5 - st.pos.x).abs();
    let dz = (f64::from(pos.z) + 0.5 - st.pos.z).abs();
    // `0.4375 + entity.getBbWidth() / 2.0F`.
    let overlap = 0.4375 + st.half.x;
    dx + 1.0E-7 > overlap || dz + 1.0E-7 > overlap
}

/// `Entity.checkInsideBlocks` (Entity) for honey and water: each block the entity's box visits along
/// `from → to`, in vanilla's order, and the block's inside effect on each (HoneyBlock). Every block's
/// entity-inside shape is `Shapes.block()` (BlockBehaviour), so every visited block counts as inside.
/// A visited water cell whose fluid box the swept box crosses (`Entity.collidedWithFluid`, Entity) sets
/// `wasTouchingWater` (`in_water`); on a physics move that also clears the fall distance the tick has
/// just banked, exactly as `checkFallDamage` reads the touch inside `Entity.move`. The no-physics
/// teleport returns before that bookkeeping, so there the touch is recorded without the reset. Returns
/// `iterations + 1`.
fn honey_walk(
    st: &mut EntityMove,
    from: Vec3,
    to: Vec3,
    max_iterations: i32,
    visited: &mut Vec<BlockPos>,
    getter: &dyn BlockGetter,
    water_resets_fall: bool,
) -> i32 {
    let half = st.half;
    let margin = 9.999999747378752E-6;
    let target = Aabb::new(to.x - half.x, to.y, to.z - half.z, to.x + half.x, to.y + half.y * 2.0, to.z + half.z)
        .deflated(margin, margin, margin);
    let mut iterations = 0;
    crate::traverse::for_each_block_intersected_between_dyn(from, to, target, &mut |pos, iteration| {
        if iteration >= max_iterations {
            return false;
        }
        iterations = iteration;
        let state = getter.block_state(pos);
        let phys = state.physics();
        if phys.has_fluid && phys.fluid_type == 1 && !visited.contains(&pos) {
            // `Entity.checkInsideBlocks`' water test for one visited cell (Entity): the box at
            // `from` swept to `to` crosses the fluid box. A cell the box only touches above its
            // surface does not count (`collidedWithFluid` inflates by the box half-size, so the
            // feet must enter the fluid, not just its voxel).
            let box_at_from = Aabb::new(
                from.x - half.x,
                from.y,
                from.z - half.z,
                from.x + half.x,
                from.y + half.y * 2.0,
                from.z + half.z,
            );
            if crate::traverse::collided_with_fluid(getter, pos, from, to, box_at_from) {
                visited.push(pos);
                st.in_water = true;
                if water_resets_fall {
                    st.fall_distance = 0.0;
                }
            }
        }
        if state.block().name() == "minecraft:honey_block" && !visited.contains(&pos) {
            visited.push(pos);
            if honey_is_sliding_down(st, pos) {
                // `doSlideMovement` (HoneyBlock): the velocity rewrite, then the fall reset.
                if let Some(vel) = fluid::honey_slide(st.vel, state, st.on_ground) {
                    st.vel = vel;
                }
                st.fall_distance = 0.0;
            }
        }
        true
    });
    iterations + 1
}

/// Component `axis` of `v` (0 = x, 1 = y, 2 = z).
fn axis_component(v: Vec3, axis: usize) -> f64 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// `v` with component `axis` replaced by `value`.
fn with_axis(v: Vec3, axis: usize, value: f64) -> Vec3 {
    match axis {
        0 => Vec3::new(value, v.y, v.z),
        1 => Vec3::new(v.x, value, v.z),
        _ => Vec3::new(v.x, v.y, value),
    }
}

/// `Entity.applyEffectsFromBlocks` for the one move of a tick (Entity). The recorded movement is `from → to`,
/// axis-dependent on `original` when the move ran its collision branch (`Movement(pos, newPosition, delta)`,
/// Entity); otherwise it is `oldPosition → position`. Honey's slide and the water touch are ported here.
fn honey_after_move(
    st: &mut EntityMove,
    from: Vec3,
    to: Vec3,
    original: Option<Vec3>,
    getter: &dyn BlockGetter,
    water_resets_fall: bool,
) {
    let mut visited: Vec<BlockPos> = Vec::new();
    let mut budget = 16;
    let actual = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let moved = actual.x * actual.x + actual.y * actual.y + actual.z * actual.z > 0.0;
    match original {
        Some(orig) if moved => {
            // `Direction.axisStepOrder` (Direction): YZX when |x| < |z|, else YXZ.
            let axes = if orig.x.abs() < orig.z.abs() { [1, 2, 0] } else { [1, 0, 2] };
            let mut pos = from;
            for axis in axes {
                let amount = axis_component(actual, axis);
                if amount != 0.0 {
                    let next = with_axis(pos, axis, axis_component(pos, axis) + amount);
                    budget -= honey_walk(st, pos, next, budget, &mut visited, getter, water_resets_fall);
                    pos = next;
                }
            }
        }
        _ => budget -= honey_walk(st, from, to, budget, &mut visited, getter, water_resets_fall),
    }
    if budget <= 0 {
        honey_walk(st, to, to, 1, &mut visited, getter, water_resets_fall);
    }
}

/// One `Entity.move(MoverType.SELF, delta)` on the server
/// (`Entity`), flags and velocity included. `st` carries the
/// pre-move state and comes out at the post-move state. `extra` is the entity
/// colliders of `Entity.collide` (`Entity`); the harness passes
/// none. `MovementEmission`'s sounds/game events and `Block.fallOn`'s damage
/// are entity-type side effects the pure function does not emit.
#[inline(always)]
pub fn entity_move<G: BlockGetter>(st: &mut EntityMove, delta: Vec3, getter: &G, extra: &[Aabb]) {
    entity_move_dyn(st, delta, getter, extra)
}

/// Non-generic core of [`entity_move`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn entity_move_dyn(st: &mut EntityMove, delta: Vec3, getter: &dyn BlockGetter, extra: &[Aabb]) {
    if st.no_physics {
        // `Entity`: teleport, flags cleared, no speed factor.
        let from = st.pos;
        st.pos = Vec3::new(st.pos.x + delta.x, st.pos.y + delta.y, st.pos.z + delta.z);
        st.horizontal_collision = false;
        st.vertical_collision = false;
        st.vertical_collision_below = false;
        st.minor_horizontal_collision = false;
        let to = st.pos;
        honey_after_move(st, from, to, None, getter, false);
        return;
    }
    let start = st.pos;
    let mut recorded: Option<Vec3> = None;
    let mut delta = delta;
    // `Entity`: leftover entanglement scales the move and drains
    // the delta movement (non-piston movers only — the probe never sends
    // MoverType.PISTON).
    let stuck_len = st.stuck_speed.x * st.stuck_speed.x
        + st.stuck_speed.y * st.stuck_speed.y
        + st.stuck_speed.z * st.stuck_speed.z;
    if stuck_len > 1.0E-7 {
        delta = Vec3::new(delta.x * st.stuck_speed.x, delta.y * st.stuck_speed.y, delta.z * st.stuck_speed.z);
        st.stuck_speed = Vec3::ZERO;
        st.vel = Vec3::ZERO;
    }
    // `maybeBackOffFromEdge` (`Entity`): the identity for every
    // non-player entity.
    let ctx = Some(crate::collide::EntityCtx {
        entity_bottom: st.pos.y,
        descending: st.descending,
        can_walk_on_powder_snow: false,
        fall_distance: st.fall_distance,
        can_stand_on_lava: st.can_stand_on_lava,
    });
    let aabb = st.aabb();
    let (movement, _flags) = collide_dyn(aabb, delta, st.step_height, st.on_ground, getter, extra, ctx);
    let movement_len = movement.x * movement.x + movement.y * movement.y + movement.z * movement.z;
    if should_apply_movement(delta, movement) {
        recorded = Some(delta);
        // `Entity`: a long fall that clips a
        // `FALLDAMAGE_RESETTING` block resets the fall distance.
        if st.fall_distance != 0.0 && movement_len >= 1.0 {
            let len = movement_len.sqrt();
            // `movement.normalize().scale(checkDistance)` (`Entity`): divide by the length, then scale.
            let check = len.min(8.0);
            let to = Vec3::new(
                st.pos.x + movement.x / len * check,
                st.pos.y + movement.y / len * check,
                st.pos.z + movement.z / len * check,
            );
            if crate::clip::clip_blocks_dyn(
                st.pos,
                to,
                getter,
                crate::clip::ShapeMode::FallDamageResetting,
                crate::clip::FluidMode::Water,
            )
            .is_some()
            {
                st.fall_distance = 0.0;
            }
        }
        st.pos = Vec3::new(st.pos.x + movement.x, st.pos.y + movement.y, st.pos.z + movement.z);
    }
    // `Entity`: the collision flags (horizontal `Mth.equal`,
    // vertical exact), refreshed unconditionally on the authoritative side.
    let x_collision = !crate::collide::mth_equal(delta.x, movement.x);
    let z_collision = !crate::collide::mth_equal(delta.z, movement.z);
    st.horizontal_collision = x_collision || z_collision;
    let moved_vertically = delta.y.abs() > 0.0;
    st.vertical_collision = delta.y != movement.y;
    st.vertical_collision_below = st.vertical_collision && delta.y < 0.0;
    st.on_ground = st.vertical_collision_below;
    check_supporting_block(st, st.on_ground, Some(movement), getter);
    if st.horizontal_collision {
        // `isHorizontalCollisionMinor` (`Entity`): false for
        // every type the harness moves.
        st.minor_horizontal_collision = false;
    } else {
        st.minor_horizontal_collision = false;
    }
    // `Entity`: `getOnPosLegacy()` = `getOnPos(0.2)` then
    // `checkFallDamage`, which is unconditional for a server entity.
    let effect_pos = entity_on_pos(st, 0.2, getter);
    let effect_state = getter.block_state(effect_pos);
    if st.in_water {
        st.fall_distance = 0.0;
    } else if st.pos.y < start.y {
        // Charge only the descent that actually changed the stored position.
        st.fall_distance -= st.pos.y - start.y;
    }
    if st.on_ground {
        st.fall_distance = 0.0;
    }
    // `Entity`: restitution (no `getMovementEmission` gate — that
    // gates only sounds and step events on the server).
    if moved_vertically && st.vertical_collision || st.horizontal_collision {
        let coll = MoveCollisions::from_move(delta, movement);
        let inp = BounceInput {
            suppressing_bounce: st.suppressing_bounce,
            entity_bounciness: st.entity_bounciness,
            gravity: st.gravity,
            air_drag: st.air_drag,
            effect_block_restitution: f64::from(effect_state.physics().bounce_restitution),
            is_living: st.is_living,
            effect_block_suppresses: mc_data::tags::block_contains(
                "suppresses_bounce",
                effect_state.block().0,
            ),
        };
        let (after, bounced) = restitute_movement_after_collisions(&inp, st.vel, movement, coll);
        st.vel = after;
        if bounced {
            st.sync_position = true;
        }
    }
    // `Entity`: the block speed factor of the block under (or in)
    // the moved entity scales the horizontal delta movement.
    let sf = entity_block_speed_factor(st, getter);
    if sf != 1.0 {
        st.vel = Vec3::new(st.vel.x * sf as f64, st.vel.y, st.vel.z * sf as f64);
    }
    // `Entity.applyEffectsFromBlocks` (Entity) runs once the tick's move and speed factor are done.
    let to = st.pos;
    honey_after_move(st, start, to, recorded, getter, true);
}
