//! Fall damage, 26.3: `LivingEntity.causeFallDamage` and `calculateFallDamage` (`LivingEntity`), the
//! landing `fallOn` overrides of the blocks an entity can land on (`Block` and the overrides listed on
//! [`landing_events`]), and the fall-distance bookkeeping of `Entity.checkFallDamage` (`Entity`).
//!
//! Pure functions. The server calls them from its landing and movement code, and `crates/parity-probe` diffs them
//! against the vanilla classes (`tools/parity/test_fall_parity.py`). The landing bounce is
//! `Entity.restituteMovementAfterCollisions`, which lives in `mc_physics::restitution`.

use mc_data::block::BlockState;

/// `Entity.checkFallDistanceAccumulation` (`Entity`): while `deltaMovement.y > -0.5` the fall
/// distance is capped at `1.0`.
pub const FALL_DISTANCE_ACCUMULATION_CAP: f64 = 1.0;
/// The `deltaY` threshold of `checkFallDistanceAccumulation` (`Entity`).
pub const FALL_DISTANCE_ACCUMULATION_DY: f64 = -0.5;
/// `Block.fallDistanceReduction` of the sixteen colored beds and of the shelf mushroom (`Blocks`,
/// both `0.5F`). Straw bed has none.
pub const HALF_FALL_DISTANCE_REDUCTION: f32 = 0.5;
/// The entity event `HoneyBlock.fallOn` broadcasts (`HoneyBlock`): the honey slide particles.
pub const HONEY_SLIDE_ENTITY_EVENT: u8 = 54;

/// The sixteen dye colors of `BED` (`Blocks`).
const BED_COLORS: [&str; 16] = [
    "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray", "light_gray", "cyan", "purple", "blue",
    "brown", "green", "red", "black",
];

/// One call the landing block's `fallOn` makes on the landing entity, in the order vanilla makes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LandingEvent {
    /// `entity.causeFallDamage(distance, modifier, damageSource)`. `source` is the damage type's message id
    /// (`fall`, or `stalagmite` from `level.damageSources().stalagmite()`).
    CauseFallDamage { distance: f64, modifier: f32, source: &'static str },
    /// `entity.playSound(sound, …)`: `big` or `small` for a living entity's fall sounds, otherwise the sound id.
    Sound(&'static str),
    /// `entity.playSound(…)` only when the `causeFallDamage` before it reported damage (`HoneyBlock`).
    SoundIfDamaged(&'static str),
    /// `level.broadcastEntityEvent(entity, id)` on a server level (`HoneyBlock`, id 54: the honey slide
    /// particles, sent to the clients that track the entity).
    EntityEvent(u8),
}

/// `LivingEntity.calculateFallDamage` (`LivingEntity`) for a non-immune entity:
/// `Mth.floor((fallDistance + 1.0E-6 - safeFallDistance) * damageModifier * fallDamageMultiplier)`.
#[inline]
pub fn calculate_fall_damage(fall_distance: f64, damage_modifier: f32, safe_fall_distance: f64, fall_damage_multiplier: f64) -> i32 {
    let base = fall_distance + 1.0e-6 - safe_fall_distance;
    (base * f64::from(damage_modifier) * fall_damage_multiplier).floor() as i32
}

/// Water cancels the banked fall distance, including upward movement.
/// Measured against the 26.4 move oracle: vanilla subtracts the f64 `dy`
/// unrounded (a `(float)ya` cast drifts ~1e-8 relative per tick and fails
/// 213/300 `entity_move` cases on the `fall=` field alone).
#[inline]
pub fn accumulate_fall_distance(current: f64, dy: f64, in_water: bool) -> f64 {
    if in_water {
        0.0
    } else if dy < 0.0 {
        current - dy
    } else {
        current
    }
}

/// `Entity.checkFallDistanceAccumulation` (`Entity`): a descent slower than `0.5` per tick, with more
/// than one block of fall, is capped at one block.
#[inline]
pub fn check_fall_distance_accumulation(current: f64, dy: f64) -> f64 {
    if dy > FALL_DISTANCE_ACCUMULATION_DY && current > 1.0 { FALL_DISTANCE_ACCUMULATION_CAP } else { current }
}

/// The `Block.fallDistanceReduction` a block has in 26.3: `0.5` on colored beds and the shelf mushroom, `0.0`
/// elsewhere (`Block` reads `1.0F - reduction` as the kept fraction of the distance).
fn fall_distance_reduction(name: &str) -> f32 {
    let colored_bed = name
        .strip_prefix("minecraft:")
        .and_then(|rest| rest.strip_suffix("_bed"))
        .is_some_and(|color| BED_COLORS.contains(&color));
    if colored_bed || name == "minecraft:shelf_mushroom" { HALF_FALL_DISTANCE_REDUCTION } else { 0.0 }
}

/// The damage modifier and the fall-distance factor a landing block applies before `causeFallDamage`
/// (`HayBlock`, `HoneyBlock`, `SlimeBlock`, `PowderSnowBlock`,
/// `PointedDripstoneBlock`, `Block`). Returns `(damage_modifier, distance_factor)`; the
/// [`landing_events`] function is the authoritative contract and uses these.
pub fn landing_modifiers(state: BlockState) -> (f64, f64) {
    let name = state.block().name();
    match name {
        "minecraft:hay_block" | "minecraft:honey_block" => (0.2, 1.0),
        "minecraft:slime_block" => (0.0, 1.0),
        "minecraft:powder_snow" => (0.0, 0.0),
        "minecraft:pointed_dripstone" if is_stalagmite_tip(state) => (2.0, 1.0),
        _ => (1.0, f64::from(1.0 - fall_distance_reduction(name))),
    }
}

/// `PointedDripstoneBlock.fallOn` (`PointedDripstoneBlock`): a stalagmite TIP adds `2.5` to the distance
/// (`STALAGMITE_FALL_DISTANCE_OFFSET`) before the usual pipeline.
pub fn fall_on_distance_offset(state: BlockState) -> f64 {
    if state.block().name() == "minecraft:pointed_dripstone" && is_stalagmite_tip(state) { 2.5 } else { 0.0 }
}

/// The damage source a landing uses: `stalagmite` on a stalagmite TIP (`PointedDripstoneBlock`), `fall`
/// otherwise.
pub fn fall_on_source(state: BlockState) -> &'static str {
    if state.block().name() == "minecraft:pointed_dripstone" && is_stalagmite_tip(state) {
        "minecraft:stalagmite"
    } else {
        "minecraft:fall"
    }
}

/// `SpeleothemBlock.isStalagmite` at the TIP (`PointedDripstoneBlock`): `TIP_DIRECTION == UP` and
/// `THICKNESS == TIP`. `TIP_MERGE` is not a landing spike (the check is an `==` on `TIP` alone).
fn is_stalagmite_tip(state: BlockState) -> bool {
    state.property("vertical_direction") == Some("up") && state.property("thickness") == Some("tip")
}

/// The `fallOn` of the block an entity lands on, as the calls it makes on the entity, in vanilla's order.
///
/// `distance` is the accumulated fall (`fallDistance`) at the landing, `suppressing_bounce` is
/// `Entity.isSuppressingBounce()` (sneaking). Overrides: `HayBlock` (`0.2`), `HoneyBlock` (slide sound, `0.2`,
/// damage sound), `SlimeBlock` (`0.0`, nothing while sneaking), `PowderSnowBlock` (no damage, a living landing
/// sound from four blocks), `PointedDripstoneBlock` (stalagmite TIP: `+2.5` and `2.0`). Everything else is
/// `Block.fallOn`: `causeFallDamage(distance × (1 − reduction), 1.0F, fall)`, which covers beds, shelf mushrooms,
/// farmland (its trample roll changes the block, not these calls) and turtle eggs.
pub fn landing_events(state: BlockState, distance: f64, suppressing_bounce: bool) -> Vec<LandingEvent> {
    let name = state.block().name();
    let cause = |distance: f64, modifier: f32, source: &'static str| LandingEvent::CauseFallDamage { distance, modifier, source };
    match name {
        // PowderSnowBlock.fallOn: no `causeFallDamage`; a sound from 4 blocks on, `small` below 7.
        "minecraft:powder_snow" => match distance {
            d if d < 4.0 => vec![],
            d if d < 7.0 => vec![LandingEvent::Sound("small")],
            _ => vec![LandingEvent::Sound("big")],
        },
        // SlimeBlock.fallOn: `causeFallDamage(fall, 0.0F)` unless sneaking.
        "minecraft:slime_block" if suppressing_bounce => vec![],
        "minecraft:slime_block" => vec![cause(distance, 0.0, "minecraft:fall")],
        // HayBlock.fallOn.
        "minecraft:hay_block" => vec![cause(distance, 0.2, "minecraft:fall")],
        // HoneyBlock.fallOn: the slide sound first, then the damage, then its sound if it hurt.
        "minecraft:honey_block" => vec![
            LandingEvent::Sound("minecraft:block.honey_block.slide"),
            LandingEvent::EntityEvent(HONEY_SLIDE_ENTITY_EVENT),
            cause(distance, 0.2, "minecraft:fall"),
            LandingEvent::SoundIfDamaged("minecraft:block.honey_block.fall"),
        ],
        // PointedDripstoneBlock.fallOn.
        "minecraft:pointed_dripstone" if is_stalagmite_tip(state) => {
            vec![cause(distance + fall_on_distance_offset(state), 2.0, "minecraft:stalagmite")]
        }
        // Block.fallOn (`Block`): `1.0F - fallDistanceReduction` is the kept fraction, in float.
        _ => {
            let (modifier, factor) = landing_modifiers(state);
            vec![cause(distance * factor, modifier as f32, "minecraft:fall")]
        }
    }
}

/// `LivingEntity.causeFallDamage` (`LivingEntity`) for one `causeFallDamage` call of a landing:
/// the impulse clamp, `calculateFallDamage` (immunity included) and the reset of the impulse
/// context on damage. `fall_distance` is the distance the landing block passed in, `entity_y` the
/// entity's Y, `impulse_impact_y` the impulse's impact Y while one is armed (a mace smash, `MaceItem`).
///
/// Returns the damage (`0` when none) and whether the impulse context is cleared. The fall distance itself resets
/// in `Entity.checkFallDamage`, which the caller runs.
#[allow(clippy::too_many_arguments)]
pub fn cause_fall_damage(
    fall_distance: f64,
    entity_y: f64,
    impulse_impact_y: Option<f64>,
    damage_modifier: f32,
    safe_fall_distance: f64,
    fall_damage_multiplier: f64,
    immune: bool,
) -> (i32, bool) {
    let mut effective = fall_distance;
    let mut impulse_cleared = false;
    if let Some(impact_y) = impulse_impact_y {
        effective = fall_distance.min(impact_y - entity_y);
        impulse_cleared = effective <= 0.0;
    }
    if immune {
        return (0, impulse_cleared);
    }
    let damage = calculate_fall_damage(effective, damage_modifier, safe_fall_distance, fall_damage_multiplier).max(0);
    (damage, impulse_cleared || damage > 0)
}

/// `FarmlandBlock.fallOn`'s trample decision (`FarmlandBlock`): `roll` is `level.getRandom().nextFloat()`,
/// drawn on every `fallOn` in a server level before any other check, and the farmland becomes dirt when it is below
/// `fallDistance - 0.5`, the landing entity is a `LivingEntity`, `canTrample` holds (a player outside spawn protection,
/// otherwise `mobGriefing`), and `bbWidth * bbWidth * bbHeight > 0.512F` (float arithmetic).
pub fn farmland_trampled(roll: f32, fall_distance: f64, living: bool, can_trample: bool, width: f32, height: f32) -> bool {
    f64::from(roll) < fall_distance - 0.5 && living && can_trample && width * width * height > 0.512
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stone() -> BlockState {
        mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state()
    }
    fn named(name: &str) -> BlockState {
        mc_data::block::Block::from_name(name).unwrap().default_state()
    }
    fn tip(direction: &str, thickness: &str) -> BlockState {
        let block = mc_data::block::Block::from_name("minecraft:pointed_dripstone").unwrap();
        let mut state = block.default_state();
        state = state.with_property("vertical_direction", direction).unwrap();
        state.with_property("thickness", thickness).unwrap()
    }

    #[test]
    fn accumulation_and_reset() {
        // checkFallDamage: !inWater && ya<0 → fallDistance -= ya (f64, no float cast).
        assert_eq!(accumulate_fall_distance(1.0, -0.08, false), 1.0 + 0.08);
        assert_eq!(accumulate_fall_distance(1.0, -0.08, true), 0.0);
        assert_eq!(accumulate_fall_distance(1.0, 0.1, false), 1.0); // rising
        // checkFallDistanceAccumulation cap.
        assert_eq!(check_fall_distance_accumulation(2.0, -0.4), 1.0);
        assert_eq!(check_fall_distance_accumulation(2.0, -0.6), 2.0);
    }

    #[test]
    fn fall_damage_formula() {
        // floor((d + 1e-6 - 3.0) * 1.0 * 1.0).
        assert_eq!(calculate_fall_damage(4.0, 1.0, 3.0, 1.0), 1);
        assert_eq!(calculate_fall_damage(3.5, 1.0, 3.0, 1.0), 0);
        assert_eq!(calculate_fall_damage(22.0, 1.0, 3.0, 1.0), 19);
        // Jump boost I raises safe_fall to 4.0 → d=4 → 0.
        assert_eq!(calculate_fall_damage(4.0, 1.0, 4.0, 1.0), 0);
        // Hay 0.2 → d=22 → floor((19)*0.2)=3.
        assert_eq!(calculate_fall_damage(22.0, 0.2, 3.0, 1.0), 3);
        assert_eq!(calculate_fall_damage(22.0, 1.0, 3.0, 0.88), 16);
    }

    #[test]
    fn landing_modifier_table() {
        assert_eq!(landing_modifiers(stone()), (1.0, 1.0));
        assert_eq!(landing_modifiers(named("minecraft:hay_block")), (0.2, 1.0));
        assert_eq!(landing_modifiers(named("minecraft:honey_block")), (0.2, 1.0));
        assert_eq!(landing_modifiers(named("minecraft:slime_block")), (0.0, 1.0));
        assert_eq!(landing_modifiers(named("minecraft:red_bed")), (1.0, 0.5));
        assert_eq!(landing_modifiers(named("minecraft:shelf_mushroom")), (1.0, 0.5));
        assert_eq!(landing_modifiers(named("minecraft:straw_bed")), (1.0, 1.0));
        assert_eq!(landing_modifiers(named("minecraft:powder_snow")), (0.0, 0.0));
    }

    /// The landing calls of each `fallOn` override, as vanilla makes them (see [`landing_events`]).
    #[test]
    fn landing_events_follow_each_fall_on_override() {
        use LandingEvent::*;
        assert_eq!(landing_events(named("minecraft:powder_snow"), 3.9, false), vec![]);
        assert_eq!(landing_events(named("minecraft:powder_snow"), 4.0, false), vec![Sound("small")]);
        assert_eq!(landing_events(named("minecraft:powder_snow"), 7.0, false), vec![Sound("big")]);
        assert_eq!(landing_events(named("minecraft:slime_block"), 9.0, true), vec![]);
        assert_eq!(
            landing_events(named("minecraft:slime_block"), 9.0, false),
            vec![CauseFallDamage { distance: 9.0, modifier: 0.0, source: "minecraft:fall" }]
        );
        assert_eq!(
            landing_events(tip("up", "tip"), 4.0, false),
            vec![CauseFallDamage { distance: 6.5, modifier: 2.0, source: "minecraft:stalagmite" }]
        );
        // A stalactite tip and the TIP_MERGE thickness are ordinary blocks: `Block.fallOn`.
        assert_eq!(
            landing_events(tip("down", "tip"), 4.0, false),
            vec![CauseFallDamage { distance: 4.0, modifier: 1.0, source: "minecraft:fall" }]
        );
        assert_eq!(
            landing_events(tip("up", "tip_merge"), 4.0, false),
            vec![CauseFallDamage { distance: 4.0, modifier: 1.0, source: "minecraft:fall" }]
        );
        assert_eq!(
            landing_events(named("minecraft:red_bed"), 5.0, false),
            vec![CauseFallDamage { distance: 2.5, modifier: 1.0, source: "minecraft:fall" }]
        );
    }

    #[test]
    fn cause_fall_damage_end_to_end() {
        // Feather-falling-free landing on stone from 22 blocks: 19 damage, impulse context cleared.
        assert_eq!(cause_fall_damage(22.0, 64.0, None, 1.0, 3.0, 1.0, false), (19, true));
        // Immune entities take nothing.
        assert_eq!(cause_fall_damage(22.0, 64.0, None, 1.0, 3.0, 1.0, true), (0, false));
        // An impulse that landed above its impact point clears the context without damage.
        assert_eq!(cause_fall_damage(22.0, 64.0, Some(60.0), 1.0, 3.0, 1.0, false), (0, true));
    }

    #[test]
    fn farmland_trample_needs_roll_living_permission_and_a_big_enough_box() {
        // A 4-block fall (3.5 threshold) under a living mob with mobGriefing: any roll below 3.5 tramples.
        assert!(farmland_trampled(0.99, 4.0, true, true, 0.6, 1.95));
        // The roll is drawn first and compared as a float: a roll at or above `fall - 0.5` keeps the farmland.
        assert!(!farmland_trampled(0.5, 1.0, true, true, 0.6, 1.95));
        assert!(!farmland_trampled(0.5, 0.5, true, true, 0.6, 1.95));
        // Non-living entities never trample, nor does a `canTrample` of false.
        assert!(!farmland_trampled(0.0, 9.0, false, true, 0.6, 1.95));
        assert!(!farmland_trampled(0.0, 9.0, true, false, 0.6, 1.95));
        // width² × height must be above 0.512: a 0.5-wide 0.5-tall mob (0.125) keeps it, a 0.6-wide 1.0-tall one (0.36) does not.
        assert!(!farmland_trampled(0.0, 9.0, true, true, 0.5, 0.5));
        assert!(!farmland_trampled(0.0, 9.0, true, true, 0.6, 1.0));
        assert!(farmland_trampled(0.0, 9.0, true, true, 0.8, 1.0));
    }

    #[test]
    fn honey_and_powder_snow_landings_play_their_sounds_and_the_slide_packet() {
        // HoneyBlock.fallOn (`HoneyBlock`): the slide sound, the slide entity event (54), the damage at
        // 0.2, then the fall sound only when that damage hurt.
        assert_eq!(
            landing_events(named("minecraft:honey_block"), 2.0, false),
            vec![
                LandingEvent::Sound("minecraft:block.honey_block.slide"),
                LandingEvent::EntityEvent(HONEY_SLIDE_ENTITY_EVENT),
                LandingEvent::CauseFallDamage { distance: 2.0, modifier: 0.2, source: "minecraft:fall" },
                LandingEvent::SoundIfDamaged("minecraft:block.honey_block.fall"),
            ]
        );
        assert_eq!(HONEY_SLIDE_ENTITY_EVENT, 54);
        // PowderSnowBlock.fallOn (`PowderSnowBlock`): sounds only, small from 4 blocks and big from 7.
        assert!(landing_events(named("minecraft:powder_snow"), 3.9, false).is_empty());
    }
 }
