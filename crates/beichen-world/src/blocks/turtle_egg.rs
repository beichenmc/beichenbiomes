//! `TurtleEggBlock` — `TurtleEggBlock`.
//!
//! Three behaviours:
//!
//! - `stepOn` — a non-sneaking entity on the egg rolls `1/100` to break
//!   one egg; `fallOn` rolls `1/3` (`Zombie` is exempt from the fall
//!   roll). Both funnel through `destroyEgg`, which gates on
//!   `canDestroyEgg` (never a `Turtle`/`Bat`, only a `LivingEntity`,
//!   and a non-player needs `mobGriefing`);
//! - `decreaseEggs` — `turtle_egg.break` at `0.7` /
//!   `0.9 + rand * 0.2`; below 2 eggs the block is destroyed (no drops), else
//!   `EGGS - 1` with `BLOCK_DESTROY` + level event 2001;
//! - `randomTick` — gated on `TURTLE_EGG_HATCH_CHANCE`
//!   (`EnvironmentAttributes`, the `day.json` track: 1.0 on
//!   ticks 21062..=21905, 0.002 elsewhere) *and* a `#minecraft:sand` block
//!   below: below `MAX_HATCH_LEVEL` 2 it cracks (`HATCH + 1` + `BLOCK_CHANGE`)
//!   and at 2 it hatches `EGGS` baby turtles at `x+0.3+i*0.2`, `z+0.3`.
//!
//! `onPlace` fires level event 2012 (the sand sparkle) on a sand base;
//! `getStateForPlacement` merges a placement onto an egg cell up to 4
//! and `canBeReplaced` allows it (`EGGS < 4`, not sneaking, same item).

use std::sync::atomic::{AtomicI32, Ordering};

use super::{prop, set};
use crate::access::LevelAccess;
use mc_data::math::BlockPos;

/// `TurtleEggBlock.MAX_HATCH_LEVEL`.
pub const MAX_HATCH_LEVEL: i32 = 2;
/// `TurtleEggBlock.MIN_EGGS`.
pub const MIN_EGGS: i32 = 1;
/// `TurtleEggBlock.MAX_EGGS`.
pub const MAX_EGGS: i32 = 4;
/// `LevelEvent.PARTICLES_TURTLE_EGG` — the `levelEvent(2012, pos, 15)` of a
/// sand placement.
const LEVEL_EVENT_EGG_SPARKLE: i32 = 2012;
/// `LevelEvent.PARTICLES_DESTROY_BLOCK` — the `levelEvent(2001, pos, id)` of a
/// broken egg.
const LEVEL_EVENT_DESTROY: i32 = 2001;

/// `EnvironmentAttributes.TURTLE_EGG_HATCH_CHANCE` (`EnvironmentAttributes`)
/// over `timeline/day.json` (`"minecraft:gameplay/turtle_egg_hatch_chance"`:
/// `ease: constant`, keyframes 1.0 at 21062 and 0.002 at 21905, `modifier:
/// maximum`). Before the first keyframe the attribute holds its default
/// (`DimensionDefaults.TURTLE_EGG_HATCH_CHANCE = 0.002`).
pub fn turtle_egg_hatch_chance(time_of_day: i64) -> f32 {
    crate::environment::day_float("gameplay/turtle_egg_hatch_chance", time_of_day, 0.002)
}

/// Test hook (`@VisibleForTesting` equivalent): pin the hatch chance, so a
/// hatch test does not have to wait for the timeline window. `None` restores
/// the timeline.
static HATCH_CHANCE_OVERRIDE: AtomicI32 = AtomicI32::new(-1);

/// Pin the hatch chance (`Some`) or restore the timeline (`None`). Tests only.
pub fn set_hatch_chance_override(chance: Option<f32>) {
    HATCH_CHANCE_OVERRIDE.store(
        chance.map(|c| (c * 1_000_000.0) as i32).unwrap_or(-1),
        Ordering::Relaxed,
    );
}

fn hatch_chance(server: &impl LevelAccess, _pos: BlockPos) -> f32 {
    let pinned = HATCH_CHANCE_OVERRIDE.load(Ordering::Relaxed);
    if pinned >= 0 {
        return pinned as f32 / 1_000_000.0;
    }
    // Only the overworld carries the `day.json` track; the nether/end
    // dimension types name their own timelines.
    if !server.dimension_spec().has_skylight {
        return 0.002;
    }
    turtle_egg_hatch_chance(server.world().level_dat.time_of_day)
}

/// `TurtleEggBlock.getHatchLevel`.
pub fn hatch_level(state: mc_data::block::BlockState) -> i32 {
    prop(state, "hatch").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0)
}

/// `TurtleEggBlock.getEggCount` (`state.getValue(EGGS)`).
pub fn egg_count(state: mc_data::block::BlockState) -> i32 {
    prop(state, "eggs").and_then(|v| v.parse::<i32>().ok()).unwrap_or(MIN_EGGS)
}

/// `TurtleEggBlock.isSand`: the block is in `#minecraft:sand`.
pub fn is_sand(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    mc_data::tags::block_contains("minecraft:sand", server.get_block(pos).block().0)
}

/// `TurtleEggBlock.onSand`.
pub fn on_sand(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    is_sand(server, BlockPos::new(pos.x, pos.y - 1, pos.z))
}

/// The entity classes `canDestroyEgg` needs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EggBreaker {
    Player,
    /// Any other `LivingEntity` (`Zombie` matters for `fallOn`).
    Living { zombie: bool },
    /// A `Turtle` or a `Bat` — never breaks an egg.
    Immune,
    /// Not a `LivingEntity` (items, projectiles, …).
    NotLiving,
}

/// `TurtleEggBlock.canDestroyEgg`.
pub fn can_destroy_egg(
    breaker: EggBreaker,
    mob_griefing: bool,
) -> bool {
    match breaker {
        EggBreaker::Immune | EggBreaker::NotLiving => false,
        EggBreaker::Player => true,
        EggBreaker::Living { .. } => mob_griefing,
    }
}

/// `TurtleEggBlock.decreaseEggs`.
pub fn decrease_eggs(server: &mut impl LevelAccess, pos: BlockPos, state: mc_data::block::BlockState) {
    let pitch = 0.9 + server.world_ticks_mut().random.next_float() * 0.2;
    server.broadcast_sound_at(pos, "minecraft:turtle_egg.break", 0.7, pitch);
    let eggs = egg_count(state);
    if eggs <= 1 {
        server.destroy_block(pos, false, None);
        return;
    }
    let next = set(state, "eggs", &(eggs - 1).to_string());
    server.set_block(pos, next, 2);
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_DESTROY,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(state)),
    );
    server.broadcast_level_event_at(LEVEL_EVENT_DESTROY, pos, state.0 as i32);
}

/// `TurtleEggBlock.destroyEgg`.
pub fn destroy_egg(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    breaker: EggBreaker,
    randomness: i32,
) {
    if state.block().name() != "minecraft:turtle_egg" {
        return;
    }
    // The 26.x rule id is `mob_griefing` (`GameRules.MOB_GRIEFING`); the camelCase name read here never matched, so
    // `get_int` fell to its `0` default and no non-player mob could break an egg.
    let mob_griefing = server.gamerule_int("mob_griefing") != 0;
    if !can_destroy_egg(breaker, mob_griefing) {
        return;
    }
    if server.world_ticks_mut().random.next_int_bound(randomness) != 0 {
        return;
    }
    decrease_eggs(server, pos, state);
}

/// `TurtleEggBlock.stepOn`, the `isSteppingCarefully` gate handled
/// by the caller.
pub fn step_on(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    breaker: EggBreaker,
) {
    destroy_egg(server, pos, state, breaker, 100);
}

/// `TurtleEggBlock.fallOn`: a `Zombie` never breaks eggs by falling.
pub fn fall_on(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    breaker: EggBreaker,
) {
    if let EggBreaker::Living { zombie: true } = breaker {
        return;
    }
    destroy_egg(server, pos, state, breaker, 3);
}

/// `TurtleEggBlock.onPlace`: the sand sparkle, once, on a sand
/// base.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos) {
    if on_sand(server, pos) {
        server.broadcast_level_event_at(LEVEL_EVENT_EGG_SPARKLE, pos, 15);
    }
}

/// `TurtleEggBlock.randomTick`.
pub fn random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: mc_data::block::BlockState) {
    if !should_update_hatch_level(server, pos) || !on_sand(server, pos) {
        return;
    }
    let hatch = hatch_level(state);
    let pitch = 0.9 + server.world_ticks_mut().random.next_float() * 0.2;
    if hatch < MAX_HATCH_LEVEL {
        server.broadcast_sound_at(pos, "minecraft:turtle_egg.crack", 0.7, pitch);
        let next = set(state, "hatch", &(hatch + 1).to_string());
        server.set_block(pos, next, 2);
        server.game_event_at(
            crate::game_event::GameEvent::BLOCK_CHANGE,
            pos,
            crate::game_event::GameEventCtx::of_state(Some(state)),
        );
        return;
    }
    server.broadcast_sound_at(pos, "minecraft:turtle_egg.hatch", 0.7, pitch);
    let eggs = egg_count(state);
    // `level.removeBlock(pos, false)` — no drops.
    server.set_block(pos, mc_data::block::BlockState::AIR, 3);
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_DESTROY,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(state)),
    );
    for i in 0..eggs {
        // `level.levelEvent(2001, pos, Block.getId(state))` per egg.
        server.broadcast_level_event_at(LEVEL_EVENT_DESTROY, pos, state.0 as i32);
        // `EntityTypes.TURTLE.create(level, BREEDING)` + `setAge(-24000)` +
        // `setHomePos(pos)` + `snapTo(x + 0.3 + i * 0.2, y, z + 0.3, 0, 0)`.
        server.push_spawn_request(crate::spawn::EntitySpawnRequest::TurtleHatch {
            pos,
            index: i,
        });
    }
}

/// `TurtleEggBlock.shouldUpdateHatchLevel`:
/// `chance > 0 && random.nextFloat() < chance`.
fn should_update_hatch_level(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    let chance = hatch_chance(server, pos);
    if chance <= 0.0 {
        return false;
    }
    server.world_ticks_mut().random.next_float() < chance
}

/// `TurtleEggBlock.getStateForPlacement`: merge onto an egg cell
/// up to `MAX_EGGS`.
pub fn state_for_placement(
    existing: mc_data::block::BlockState,
    default_state: mc_data::block::BlockState,
) -> mc_data::block::BlockState {
    if existing.block().name() == "minecraft:turtle_egg" {
        let eggs = egg_count(existing).min(MAX_EGGS - 1) + 1;
        set(existing, "eggs", &eggs.min(MAX_EGGS).to_string())
    } else {
        default_state
    }
}

/// `TurtleEggBlock.canBeReplaced`: not sneaking, the same item in
/// hand and `EGGS < 4`.
pub fn can_be_replaced(state: mc_data::block::BlockState, sneaking: bool, same_item: bool) -> bool {
    !sneaking && same_item && egg_count(state) < MAX_EGGS
}
