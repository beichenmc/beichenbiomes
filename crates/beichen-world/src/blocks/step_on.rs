//! `Block.stepOn` (`Block`) and the per-block overrides a
//! moving entity hits — the one shared table for players and mobs.
//!
//! Vanilla calls it from `Entity.applyEffectsFromBlocks` (`Entity`)
//! once per move while the entity is on the ground: the supporting cell
//! (`getOnPosLegacy`, = feet − 0.2) has its block's `stepOn`
//! run with `(level, pos, onState, entity)`. `isSpectator`
//! (`isAffectedByBlocks`) gates the whole call; `isSteppingCarefully`
//! (`Entity`, the sneak key) gates only the arms that test it
//! themselves (magma, redstone ore, slime, turtle egg), not the sculk sensor or shrieker.
//!
//! The overrides (`grep 'void stepOn' vanilla-reference`):
//! - `MagmaBlock.stepOn` (`MagmaBlock`) — 1.0 `hot_floor` on a
//!   `LivingEntity` that is not stepping carefully;
//! - `RedStoneOreBlock.stepOn` (`RedStoneOreBlock`) —
//!   `interact` lights the ore and spawns particles;
//! - `SlimeBlock.stepOn` (`SlimeBlock`) — a nearly-horizontal
//!   landing is damped to `0.4 + |dy| * 0.2` horizontally;
//! - `TurtleEggBlock.stepOn` (`TurtleEggBlock`) — `destroyEgg`
//!   with 1/100 odds;
//! - `SculkSensorBlock.stepOn` (`SculkSensorBlock`) — a
//!   `forceScheduleVibration(STEP)` while the sensor can activate, never for
//!   a warden;
//! - `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`) — the
//!   player standing on it runs `tryShriek`.
//!
//! `SoundListener`-style arms are absent because vanilla has none: the table
//! is exhaustive over the `stepOn` overrides above.

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use crate::access::LevelAccess;
use crate::game_event::{GameEvent, GameEventCtx, SourceFlags};
use crate::update::EntityId;

/// O(1) precomputed `Block.stepOn` classification for a [`BlockState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StepOnKind {
    None = 0,
    Magma = 1,
    Slime = 2,
    RedstoneOre = 3,
    TurtleEgg = 4,
    SculkSensor = 5,
    CalibratedSculkSensor = 6,
    SculkShrieker = 7,
    BrittleIce = 8,
}

/// Classify a block registry name into its [`StepOnKind`].
#[inline]
pub fn classify_block_name(name: &str) -> StepOnKind {
    match name {
        "minecraft:magma_block" => StepOnKind::Magma,
        "minecraft:slime_block" => StepOnKind::Slime,
        "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore" => StepOnKind::RedstoneOre,
        "minecraft:turtle_egg" => StepOnKind::TurtleEgg,
        "minecraft:sculk_sensor" => StepOnKind::SculkSensor,
        "minecraft:calibrated_sculk_sensor" => StepOnKind::CalibratedSculkSensor,
        "minecraft:sculk_shrieker" => StepOnKind::SculkShrieker,
        "minecraft:brittle_ice" => StepOnKind::BrittleIce,
        _ => StepOnKind::None,
    }
}

/// L1-resident (~28 KiB) per-`BlockState` LUT for O(1) `stepOn` dispatch.
static STEP_ON_LUT: LazyLock<Box<[StepOnKind]>> = LazyLock::new(|| {
    let count = mc_data::block::state_count();
    let mut lut = vec![StepOnKind::None; count];
    for id in 0..count {
        let state = BlockState(id as u16);
        lut[id] = classify_block_name(state.block().name());
    }
    lut.into_boxed_slice()
});

/// O(1) precomputed `stepOn` classification for `state`.
#[inline(always)]
pub fn classify(state: BlockState) -> StepOnKind {
    STEP_ON_LUT
        .get(state.0 as usize)
        .copied()
        .unwrap_or(StepOnKind::None)
}

/// Who is stepping: the gates differ per kind (`LivingEntity` for the magma
/// burn, a `ServerPlayer` for the shrieker's `tryGetPlayer`), and the warden
/// never reaches the sensor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stepper {
    /// `Entity.isSteppingCarefully` (`Entity`).
    pub stepping_carefully: bool,
    /// `Entity instanceof LivingEntity` — the magma and slime arms.
    pub living: bool,
    /// `Entity instanceof Player` — the shrieker's `tryGetPlayer`.
    pub player: bool,
    /// `Entity.is(EntityTypes.WARDEN)` — the sensor's exclusion.
    pub warden: bool,
    /// The entity type's registry name (`EntityType`): the brittle-ice
    /// arm's `#does_not_break_brittle_ice` exemption.
    pub entity_type_name: &'static str,
    /// `Entity.getDeltaMovement()`.
    pub delta: Vec3,
    /// `Entity.position()`.
    pub position: Vec3,
    /// The entity itself, for the events that carry it as the source.
    pub entity: EntityId,
}

/// `Entity.getOnPosLegacy()` (`Entity`): the cell supporting
/// the entity, i.e. `getOnPos(0.2F)` — feet minus 0.2, floored.
#[inline]
pub fn on_pos_legacy(position: Vec3) -> BlockPos {
    BlockPos::new(
        position.x.floor() as i32,
        (position.y - 0.2).floor() as i32,
        position.z.floor() as i32,
    )
}

/// The arms of the table that need the host: `hurt` (magma) and the delta
/// write (slime) live on the server's entity stores, which the world crate
/// does not own. Exactly one arm runs per call — vanilla picks the block's
/// own `stepOn` override, and each override's `super.stepOn` is a no-op.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepOnEffect {
    /// Nothing outside the world crate.
    Nothing,
    /// `MagmaBlock.stepOn` (`MagmaBlock`): `entity.hurt(hotFloor,
    /// 1.0F)`.
    HotFloor,
    /// `SlimeBlock.stepOn` (`SlimeBlock`): the horizontal scale
    /// `0.4 + |dy| * 0.2` to apply to the entity's delta.
    DampHorizontal(f64),
}

/// `Block.stepOn` for the cell `entity` stands on — `applyEffectsFromBlocks`'s
/// `effectState.getBlock().stepOn(level, effectPos, effectState, entity)`
/// (`Entity`).
///
/// `on_state` is the supporting cell's state. Every arm runs in vanilla's
/// order; each override ends with `super.stepOn`, which is a no-op here.
#[inline(always)]
pub fn step_on<A: LevelAccess>(
    access: &mut A,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
) -> StepOnEffect {
    step_on_dyn(access, pos, on_state, stepper)
}

/// Pure fast-path `Block.stepOn` evaluation for blocks and preconditions that
/// never need a [`LevelAccess`] (and therefore never need a `LevelCtx`).
///
/// Returns:
/// - `Some(effect)` when `step_on` is completely resolved without world access
///   (ordinary blocks, magma, slime, or guarded special blocks whose cheap
///   preconditions fail).
/// - `None` when the block needs a live [`LevelAccess`] to mutate state, roll
///   level RNG, or emit vibrations/shrieks.
#[inline]
pub fn try_step_on_pure(on_state: BlockState, stepper: Stepper) -> Option<StepOnEffect> {
    let careful = stepper.stepping_carefully;
    match classify(on_state) {
        StepOnKind::None => Some(StepOnEffect::Nothing),
        // `MagmaBlock.stepOn`.
        StepOnKind::Magma => Some(if stepper.living && !careful {
            StepOnEffect::HotFloor
        } else {
            StepOnEffect::Nothing
        }),
        // `SlimeBlock.stepOn`.
        StepOnKind::Slime => {
            let abs_dy = stepper.delta.y.abs();
            Some(if abs_dy < 0.1 && !careful {
                StepOnEffect::DampHorizontal(0.4 + abs_dy * 0.2)
            } else {
                StepOnEffect::Nothing
            })
        }
        // `RedStoneOreBlock.stepOn` → `interact`: only mutates when `!careful && lit != true`.
        StepOnKind::RedstoneOre => {
            if careful || on_state.property("lit") == Some("true") {
                Some(StepOnEffect::Nothing)
            } else {
                None
            }
        }
        // `TurtleEggBlock.stepOn`: gated on `!careful` and living/player breaker.
        StepOnKind::TurtleEgg => {
            if careful || (!stepper.player && !stepper.living) {
                Some(StepOnEffect::Nothing)
            } else {
                None
            }
        }
        // `SculkSensorBlock.stepOn`: no sneak check; skips wardens and non-inactive sensors.
        StepOnKind::SculkSensor | StepOnKind::CalibratedSculkSensor => {
            if stepper.warden || !crate::sculk_sensor::can_activate(on_state) {
                Some(StepOnEffect::Nothing)
            } else {
                None
            }
        }
        // `SculkShriekerBlock.stepOn`: no sneak check; skips non-players.
        StepOnKind::SculkShrieker => {
            if !stepper.player {
                Some(StepOnEffect::Nothing)
            } else {
                None
            }
        }
        // `BrittleIceBlock.stepOn` (`BrittleIceBlock`): only a living,
        // non-careful entity outside `#does_not_break_brittle_ice`
        // cracks the cell; everyone else resolves pure.
        StepOnKind::BrittleIce => {
            if !stepper.living || careful || !entity_breaks_brittle_ice(stepper.entity_type_name) {
                Some(StepOnEffect::Nothing)
            } else {
                None
            }
        }
    }
}

/// Whether `entity_type_name` cracks brittle ice: every living type
/// except the `#does_not_break_brittle_ice` members (the frostbite and
/// the stray in 26.4). Unknown names crack it (the default arm).
fn entity_breaks_brittle_ice(entity_type_name: &str) -> bool {
    let Some(entity_type) = mc_data::entity::EntityType::from_name(entity_type_name) else {
        return true;
    };
    !mc_data::tags::contains(
        "minecraft:entity_type",
        "minecraft:does_not_break_brittle_ice",
        entity_type.0,
    )
}

/// Non-generic core of [`step_on`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn step_on_dyn(
    mut access: &mut dyn LevelAccess,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
) -> StepOnEffect {
    if let Some(effect) = try_step_on_pure(on_state, stepper) {
        return effect;
    }
    let access = &mut access;
    match classify(on_state) {
        // `RedStoneOreBlock.stepOn` → `interact`: LIT=true when unlit.
        StepOnKind::RedstoneOre => {
            if let Some(lit) = on_state.with_property("lit", "true") {
                let _ = access.set_block(pos, lit, 3);
            }
        }
        // `TurtleEggBlock.stepOn`.
        StepOnKind::TurtleEgg => {
            // `destroyEgg(level, onState, pos, entity, 100)` then `canDestroyEgg`: a
            // player always passes, any other living entity needs `mob_griefing`, a non-living entity never does. A
            // `Turtle` or `Bat` never breaks one: the mob tick (`mobs::living_base_tick`) does not enter the table
            // for them over an egg.
            let breaker = if stepper.player {
                crate::blocks::turtle_egg::EggBreaker::Player
            } else if stepper.living {
                crate::blocks::turtle_egg::EggBreaker::Living { zombie: false }
            } else {
                crate::blocks::turtle_egg::EggBreaker::NotLiving
            };
            if crate::blocks::turtle_egg::can_destroy_egg(breaker, access.gamerule_int("mob_griefing") != 0) {
                crate::blocks::turtle_egg::step_on(access, pos, on_state, breaker);
            }
        }
        // `SculkSensorBlock.stepOn`.
        StepOnKind::SculkSensor => {
            step_on_sculk_sensor(*access, pos, on_state, stepper, false);
        }
        StepOnKind::CalibratedSculkSensor => {
            step_on_sculk_sensor(*access, pos, on_state, stepper, true);
        }
        // `SculkShriekerBlock.stepOn`.
        StepOnKind::SculkShrieker => {
            crate::sculk_shrieker::try_shriek(access, pos, Some(stepper.entity));
        }
        // `BrittleIceBlock.stepOn` (`BrittleIceBlock`): one `AGE` crack
        // per step, melting at max age (misc::brittle_ice_step_on).
        StepOnKind::BrittleIce => {
            crate::blocks::misc::brittle_ice_step_on(access, pos, on_state);
        }
        StepOnKind::None | StepOnKind::Magma | StepOnKind::Slime => {}
    }
    StepOnEffect::Nothing
}

/// `SculkSensorBlock.stepOn`'s `forceScheduleVibration` arm
/// (`SculkSensorBlock`): `canActivate(onState)`, never for a
/// warden, the sensor BE present and its `canReceiveVibration(STEP)` true,
/// then `getListener().forceScheduleVibration(STEP, Context.of(entity),
/// entity.position())` — no validity or occlusion pass, since the entity is
/// standing on the sensor itself.
#[inline(never)]
fn step_on_sculk_sensor(
    mut access: &mut dyn LevelAccess,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
    calibrated: bool,
) {
    let access = &mut access;
    use crate::sculk_sensor::{can_activate, SensorUser};
    use crate::vibration;

    if stepper.warden || !can_activate(on_state) {
        return;
    }
    let back_signal = if calibrated {
        crate::sculk_sensor::calibrated_back_signal(access, pos, on_state)
    } else {
        0
    };
    let user = SensorUser { pos, calibrated, back_signal };
    let ctx = GameEventCtx::of_source(Some(stepper.entity));
    {
        let world = access.world();
        if !crate::vibration::User::can_receive_vibration(&user, world, pos, GameEvent::STEP, &ctx) {
            return;
        }
    }
    // `Context.of(entity)` for the scheduled vibration and `Context.of(onState)`
    // for the gate above — the two differ, so build them separately.
    let Some(mut data) = access
        .world_mut()
        .sculk_sensor_mut(pos)
        .map(|s| std::mem::take(&mut s.vibration))
    else {
        return;
    };
    let source = source_flags(access, stepper.entity);
    let game_time = access.world_ticks().game_time();
    vibration::force_schedule_vibration(
        &mut data,
        &user,
        GameEvent::STEP,
        &ctx,
        stepper.position,
        source,
        game_time,
    );
    if let Some(entry) = access.world_mut().sculk_sensor_mut(pos) {
        entry.vibration = data;
    }
}

/// `LevelAccess::game_event_source` (`VibrationInfo`'s captured flags).
fn source_flags<A: LevelAccess>(access: &A, eid: EntityId) -> Option<SourceFlags> {
    access.game_event_source(eid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    fn player_stepper(careful: bool, dy: f64) -> Stepper {
        Stepper {
            stepping_carefully: careful,
            living: true,
            player: true,
            warden: false,
            entity_type_name: "minecraft:player",
            delta: Vec3::new(0.2, dy, -0.1),
            position: Vec3::new(0.5, 65.0, 0.5),
            entity: 1,
        }
    }

    #[test]
    fn classify_matches_string_table_for_every_mc_data_block_state() {
        let count = mc_data::block::state_count();
        assert!(count > 0, "mc-data block state table must be loaded");
        let mut counts = [0usize; 9];
        for id in 0..count {
            let state = BlockState(id as u16);
            let expected = match state.block().name() {
                "minecraft:magma_block" => StepOnKind::Magma,
                "minecraft:slime_block" => StepOnKind::Slime,
                "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore" => {
                    StepOnKind::RedstoneOre
                }
                "minecraft:turtle_egg" => StepOnKind::TurtleEgg,
                "minecraft:sculk_sensor" => StepOnKind::SculkSensor,
                "minecraft:calibrated_sculk_sensor" => StepOnKind::CalibratedSculkSensor,
                "minecraft:sculk_shrieker" => StepOnKind::SculkShrieker,
                "minecraft:brittle_ice" => StepOnKind::BrittleIce,
                _ => StepOnKind::None,
            };
            let actual = classify(state);
            assert_eq!(
                actual,
                expected,
                "mismatch for state id {id} ({})",
                state.block().name()
            );
            counts[actual as usize] += 1;
        }
        // Every non-None variant must be populated in vanilla 26.4 block states.
        for kind in [
            StepOnKind::None,
            StepOnKind::Magma,
            StepOnKind::Slime,
            StepOnKind::RedstoneOre,
            StepOnKind::TurtleEgg,
            StepOnKind::SculkSensor,
            StepOnKind::CalibratedSculkSensor,
            StepOnKind::SculkShrieker,
            StepOnKind::BrittleIce,
        ] {
            assert!(
                counts[kind as usize] > 0,
                "expected at least one state classified as {kind:?}"
            );
        }
    }

    #[test]
    fn try_step_on_pure_fast_paths_and_preconditions() {
        let default = |name: &str| Block::from_name(name).expect(name).default_state();

        // Ordinary blocks always short-circuit to Nothing.
        for name in [
            "minecraft:air",
            "minecraft:stone",
            "minecraft:grass_block",
            "minecraft:dirt",
            "minecraft:oak_planks",
        ] {
            assert_eq!(
                try_step_on_pure(default(name), player_stepper(false, 0.0)),
                Some(StepOnEffect::Nothing),
                "ordinary block {name} must resolve purely"
            );
        }

        // Magma: living + !careful => HotFloor; careful or non-living => Nothing.
        let magma = default("minecraft:magma_block");
        assert_eq!(
            try_step_on_pure(magma, player_stepper(false, 0.0)),
            Some(StepOnEffect::HotFloor)
        );
        assert_eq!(
            try_step_on_pure(magma, player_stepper(true, 0.0)),
            Some(StepOnEffect::Nothing)
        );
        let mut non_living = player_stepper(false, 0.0);
        non_living.living = false;
        non_living.player = false;
        assert_eq!(
            try_step_on_pure(magma, non_living),
            Some(StepOnEffect::Nothing)
        );

        // Slime: |dy| < 0.1 && !careful => DampHorizontal(0.4 + |dy| * 0.2).
        let slime = default("minecraft:slime_block");
        assert_eq!(
            try_step_on_pure(slime, player_stepper(false, 0.0)),
            Some(StepOnEffect::DampHorizontal(0.4))
        );
        assert_eq!(
            try_step_on_pure(slime, player_stepper(false, -0.05)),
            Some(StepOnEffect::DampHorizontal(0.4 + 0.05 * 0.2))
        );
        assert_eq!(
            try_step_on_pure(slime, player_stepper(false, 0.1)),
            Some(StepOnEffect::Nothing)
        );
        assert_eq!(
            try_step_on_pure(slime, player_stepper(false, -0.25)),
            Some(StepOnEffect::Nothing)
        );
        assert_eq!(
            try_step_on_pure(slime, player_stepper(true, 0.0)),
            Some(StepOnEffect::Nothing)
        );

        // Redstone ore & deepslate redstone ore: unlit + !careful needs level; lit or careful short-circuits.
        for ore_name in ["minecraft:redstone_ore", "minecraft:deepslate_redstone_ore"] {
            let unlit = default(ore_name).with_property("lit", "false").unwrap();
            let lit = default(ore_name).with_property("lit", "true").unwrap();
            assert_eq!(try_step_on_pure(unlit, player_stepper(false, 0.0)), None);
            assert_eq!(
                try_step_on_pure(unlit, player_stepper(true, 0.0)),
                Some(StepOnEffect::Nothing)
            );
            assert_eq!(
                try_step_on_pure(lit, player_stepper(false, 0.0)),
                Some(StepOnEffect::Nothing)
            );
            assert_eq!(
                try_step_on_pure(lit, player_stepper(true, 0.0)),
                Some(StepOnEffect::Nothing)
            );
        }

        // Turtle egg: careful or non-living short-circuits; player/living + !careful needs level.
        let egg = default("minecraft:turtle_egg");
        assert_eq!(try_step_on_pure(egg, player_stepper(false, 0.0)), None);
        assert_eq!(
            try_step_on_pure(egg, player_stepper(true, 0.0)),
            Some(StepOnEffect::Nothing)
        );
        assert_eq!(
            try_step_on_pure(egg, non_living),
            Some(StepOnEffect::Nothing)
        );

        // Sculk sensor & calibrated sculk sensor: warden or non-inactive short-circuits; sneaking still activates!
        for sensor_name in ["minecraft:sculk_sensor", "minecraft:calibrated_sculk_sensor"] {
            let inactive = default(sensor_name)
                .with_property("sculk_sensor_phase", "inactive")
                .unwrap();
            let active = default(sensor_name)
                .with_property("sculk_sensor_phase", "active")
                .unwrap();
            let cooldown = default(sensor_name)
                .with_property("sculk_sensor_phase", "cooldown")
                .unwrap();
            assert_eq!(try_step_on_pure(inactive, player_stepper(false, 0.0)), None);
            assert_eq!(
                try_step_on_pure(inactive, player_stepper(true, 0.0)),
                None,
                "sneaking does not gate sculk sensor stepOn"
            );
            assert_eq!(
                try_step_on_pure(active, player_stepper(false, 0.0)),
                Some(StepOnEffect::Nothing)
            );
            assert_eq!(
                try_step_on_pure(cooldown, player_stepper(false, 0.0)),
                Some(StepOnEffect::Nothing)
            );
            let mut warden = player_stepper(false, 0.0);
            warden.player = false;
            warden.warden = true;
            assert_eq!(
                try_step_on_pure(inactive, warden),
                Some(StepOnEffect::Nothing)
            );
        }

        // Sculk shrieker: non-player short-circuits; player (even sneaking) needs level.
        let shrieker = default("minecraft:sculk_shrieker");
        assert_eq!(try_step_on_pure(shrieker, player_stepper(false, 0.0)), None);
        assert_eq!(
            try_step_on_pure(shrieker, player_stepper(true, 0.0)),
            None,
            "sneaking does not gate sculk shrieker stepOn"
        );
        let mut mob = player_stepper(false, 0.0);
        mob.player = false;
        assert_eq!(
            try_step_on_pure(shrieker, mob),
            Some(StepOnEffect::Nothing)
        );
    }

    /// `BrittleIceBlock.stepOn` gates: a walking player reaches the
    /// level arm; careful stepping, non-living entities, and the
    /// `#does_not_break_brittle_ice` types (stray, frostbite) resolve
    /// pure. Unknown type names crack it (the tag lookup misses).
    #[test]
    fn brittle_ice_step_on_pure_gates() {
        let brittle = Block::from_name("minecraft:brittle_ice")
            .expect("brittle_ice")
            .default_state();
        assert_eq!(classify(brittle), StepOnKind::BrittleIce);
        assert_eq!(try_step_on_pure(brittle, player_stepper(false, 0.0)), None);
        assert_eq!(
            try_step_on_pure(brittle, player_stepper(true, 0.0)),
            Some(StepOnEffect::Nothing),
            "careful stepping does not crack brittle ice"
        );
        let mut item = player_stepper(false, 0.0);
        item.living = false;
        item.player = false;
        assert_eq!(
            try_step_on_pure(brittle, item),
            Some(StepOnEffect::Nothing),
            "non-living entities do not crack brittle ice"
        );
        for exempt in ["minecraft:stray", "minecraft:frostbite"] {
            let mut immune = player_stepper(false, 0.0);
            immune.player = false;
            immune.entity_type_name = exempt;
            assert_eq!(
                try_step_on_pure(brittle, immune),
                Some(StepOnEffect::Nothing),
                "{exempt} is in #does_not_break_brittle_ice"
            );
        }
        let mut zombie = player_stepper(false, 0.0);
        zombie.player = false;
        zombie.entity_type_name = "minecraft:zombie";
        assert_eq!(
            try_step_on_pure(brittle, zombie),
            None,
            "an ordinary living mob cracks brittle ice"
        );
    }
}
