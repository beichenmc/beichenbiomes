//! `DiodeBlock`, `RepeaterBlock` and `ComparatorBlock` plumbing (26.3): the
//! one-way redstone diodes. Ports `world/level/block/DiodeBlock` and
//! `RepeaterBlock` (`.vanilla-26.3/src/vanilla`). The comparator's
//! own behaviour lives in `comparator.rs`; this module dispatches to it.

use super::comparator;
use super::connect::offset;
use super::redstone::{direct_signal, signal};
use super::redstone_wire::{is_signal_source, is_wire, power};
use super::{dir, misc, prop, set, sturdy_rigid};
use crate::access::{LevelAccess, ShapeContext};
use crate::neighbor;
use crate::update::drop_block_resources;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `TickPriority` (`world/ticks/TickPriority`).
const NORMAL: i32 = 0;
const HIGH: i32 = -1;
const VERY_HIGH: i32 = -2;
const EXTREMELY_HIGH: i32 = -3;

/// `instanceof DiodeBlock`: the repeater and the comparator.
pub fn is_diode(state: BlockState) -> bool {
    is_repeater(state) || is_comparator(state)
}

/// The repeater (`RepeaterBlock`).
fn is_repeater(state: BlockState) -> bool {
    state.block().name() == "minecraft:repeater"
}

/// The comparator (`ComparatorBlock`).
pub fn is_comparator(state: BlockState) -> bool {
    state.block().name() == "minecraft:comparator"
}

/// `state.getValue(FACING)`.
fn facing(state: BlockState) -> u8 {
    prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH)
}

pub(super) fn powered(state: BlockState) -> bool {
    prop(state, "powered") == Some("true")
}

fn flag(on: bool) -> &'static str {
    if on {
        "true"
    } else {
        "false"
    }
}

/// `RepeaterBlock.getDelay` (`RepeaterBlock`): `DELAY * 2`.
fn delay_ticks(state: BlockState) -> i32 {
    let delay: i32 = prop(state, "delay").and_then(|v| v.parse().ok()).unwrap_or(1);
    delay * 2
}

/// `DiodeBlock.getInputSignal` (`DiodeBlock`): the signal the block
/// in front feeds in, or the wire power there when that is the stronger input.
pub(super) fn input_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> i32 {
    let d = facing(state);
    let target = offset(pos, d);
    let input = signal(world, target, d);
    if input >= 15 {
        return input;
    }
    let target_state = world.get_block(target);
    let wire = if is_wire(target_state) { power(target_state) } else { 0 };
    input.max(wire)
}

/// `SignalGetter.getControlInputSignal` (`SignalGetter`). `only_diodes`
/// is `DiodeBlock.sideInputDiodesOnly`, true for the repeater: then only a diode's
/// direct output counts. The comparator also counts redstone blocks, wire power,
/// and signal sources.
fn control_input_signal(world: &impl ShapeContext, pos: BlockPos, d: u8, only_diodes: bool) -> i32 {
    let target = world.get_block(pos);
    if only_diodes {
        return if is_diode(target) { direct_signal(world, pos, d, true) } else { 0 };
    }
    if target.block().name() == "minecraft:redstone_block" {
        15
    } else if is_wire(target) {
        power(target)
    } else if is_signal_source(target) {
        direct_signal(world, pos, d, true)
    } else {
        0
    }
}

/// `DiodeBlock.getAlternateSignal` (`DiodeBlock`): the stronger of
/// the two side inputs, clockwise and counter-clockwise of `FACING`.
pub(super) fn alternate_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> i32 {
    let d = facing(state);
    let cw = dir::clockwise(d);
    let ccw = dir::counter_clockwise(d);
    let only_diodes = is_repeater(state);
    control_input_signal(world, offset(pos, cw), cw, only_diodes)
        .max(control_input_signal(world, offset(pos, ccw), ccw, only_diodes))
}

/// `RepeaterBlock.isLocked` (`RepeaterBlock`): `getAlternateSignal > 0`.
pub fn is_locked(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    is_repeater(state) && alternate_signal(world, pos, state) > 0
}

/// `DiodeBlock.shouldTurnOn` (`DiodeBlock`).
fn should_turn_on(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    if is_comparator(state) {
        return comparator::should_turn_on(world, pos, state);
    }
    input_signal(world, pos, state) > 0
}

/// `DiodeBlock.shouldPrioritize` (`DiodeBlock`): a diode directly behind
/// this one that faces away from it outranks this diode's pending update.
pub(super) fn should_prioritize(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let d = dir::opposite(facing(state));
    let behind = world.get_block(offset(pos, d));
    is_diode(behind) && facing(behind) != d
}

/// `DiodeBlock.canSurvive` → `canSurviveOn` (`DiodeBlock`): rigid
/// support below.
pub fn can_survive(world: &impl ShapeContext, pos: BlockPos) -> bool {
    sturdy_rigid(world, offset(pos, dir::DOWN), dir::UP)
}

/// `DiodeBlock.tick` (`DiodeBlock`): moves `POWERED` toward the
/// input, arming the delayed step when the output lags behind.
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if is_comparator(state) {
        return comparator::tick(server, pos, state);
    }
    if is_locked(&*server, pos, state) {
        return;
    }
    let on = powered(state);
    let should = should_turn_on(&*server, pos, state);
    if on && !should {
        server.set_block(pos, set(state, "powered", "false"), 2);
    } else if !on {
        server.set_block(pos, set(state, "powered", "true"), 2);
        if !should {
            server.schedule_block_tick(pos, state.block(), delay_ticks(state), VERY_HIGH);
        }
    }
}

/// `DiodeBlock.checkTickOnNeighbor` (`DiodeBlock`): schedules the
/// update that moves `POWERED` toward the input, unless the diode is locked,
/// already in step, or already queued for this tick.
fn check_tick_on_neighbor(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if is_comparator(state) {
        return comparator::check_tick_on_neighbor(server, pos, state);
    }
    if is_locked(&*server, pos, state) {
        return;
    }
    let on = powered(state);
    let should = should_turn_on(&*server, pos, state);
    if on == should || server.world_ticks().block_tick_will_run(pos, state.block()) {
        return;
    }
    let priority = if should_prioritize(&*server, pos, state) {
        EXTREMELY_HIGH
    } else if on {
        VERY_HIGH
    } else {
        HIGH
    };
    server.schedule_block_tick(pos, state.block(), delay_ticks(state), priority);
}

/// `DiodeBlock.neighborChanged` (`DiodeBlock`).
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if can_survive(&*server, pos) {
        check_tick_on_neighbor(server, pos, state);
        return;
    }
    // `dropResources(state, level, pos)`, then `removeBlock(pos, false)`.
    drop_block_resources(server, pos, state, None);
    server.set_block(pos, BlockState::AIR, 3);
    for d in dir::ALL {
        neighbor::update_neighbors_at(server, offset(pos, d), state.block());
    }
}

/// `DiodeBlock.updateNeighborsInFront` (`DiodeBlock`): the block
/// behind this diode hears the change, then its other neighbours, except the face that points back at this
/// diode (the experimental orientation argument is dropped).
/// `ObserverBlock.updateNeighborsInFront` (`ObserverBlock`): the same
/// two calls on the observer's FACING side, so `observer.rs` shares this fn.
pub(super) fn update_neighbors_in_front(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let d = facing(state);
    let behind = offset(pos, dir::opposite(d));
    neighbor::neighbor_changed(server, behind, pos, state.block());
    neighbor::update_neighbors_at_except_from_facing(server, behind, state.block(), d);
}

/// `DiodeBlock.onPlace` (`DiodeBlock`).
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    update_neighbors_in_front(server, pos, state);
}

/// `DiodeBlock.affectNeighborsAfterRemoval` (`DiodeBlock`): skipped
/// when a piston moved the block.
pub fn affect_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, moved: bool) {
    if !moved {
        update_neighbors_in_front(server, pos, state);
    }
}

/// `DiodeBlock.setPlacedBy` (`DiodeBlock`): a diode placed on a live
/// input arms a one-tick startup update.
pub fn set_placed_by(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if should_turn_on(&*server, pos, state) {
        server.schedule_block_tick(pos, state.block(), 1, NORMAL);
    }
}

/// `RepeaterBlock.getStateForPlacement` (`RepeaterBlock`): the
/// opposite-of-player facing (`DiodeBlock`), then `LOCKED` from the
/// side inputs of that facing.
pub fn state_for_placement(world: &impl ShapeContext, me: BlockState, yaw: f32, pos: BlockPos) -> BlockState {
    let placed = misc::facing_opposite_place(me, yaw);
    if is_comparator(me) {
        return placed;
    }
    set(placed, "locked", flag(is_locked(world, pos, placed)))
}

/// `RepeaterBlock.updateShape` (`RepeaterBlock`).
pub fn update_shape(
    world: &impl ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN && !sturdy_rigid(world, neighbor_pos, dir::UP) {
        return BlockState::AIR;
    }
    if is_comparator(state) {
        return state;
    }
    if dir::axis(dir_to_neighbor) != dir::axis(facing(state)) {
        return set(state, "locked", flag(is_locked(world, pos, state)));
    }
    state
}

/// `RepeaterBlock.useWithoutItem` (`RepeaterBlock`), after its
/// `mayBuild` check: `state.cycle(DELAY)` with `setBlockAndUpdate` (flags 3).
fn cycle_delay(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let next = match prop(state, "delay") {
        Some("1") => "2",
        Some("2") => "3",
        Some("3") => "4",
        _ => "1",
    };
    server.set_block(pos, set(state, "delay", next), 3);
}

/// `RepeaterBlock.useWithoutItem` (`RepeaterBlock`) and
/// `ComparatorBlock.useWithoutItem` (`ComparatorBlock`), past the
/// `mayBuild` check: the repeater cycles its delay, the comparator its mode.
pub fn use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if is_comparator(state) {
        comparator::cycle_mode(server, pos, state);
    } else {
        cycle_delay(server, pos, state);
    }
}
