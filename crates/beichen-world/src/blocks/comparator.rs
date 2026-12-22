//! `ComparatorBlock` (26.3): the compare/subtract mode, the output signal kept in
//! the comparator's block entity, and the 2-tick delay. Ports
//! `world/level/block/ComparatorBlock` and `entity/ComparatorBlockEntity`
//! (`.vanilla-26.3/src/vanilla`). The plumbing it shares with the repeater
//! (input and side signals, neighbour updates) stays in `diode.rs`, which
//! dispatches here for `minecraft:comparator`.
//!
//! The input reads the analog outputs of `blocks::analog` and the item frame behind a
//! conductor (`ComparatorBlock.getInputSignal`, `ComparatorBlock`).

use super::diode::{alternate_signal, input_signal, powered, should_prioritize, update_neighbors_in_front};
use super::{prop, set};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `ComparatorBlock.getDelay` (`ComparatorBlock`).
const DELAY: i32 = 2;
/// `TickPriority.NORMAL` / `TickPriority.HIGH` (`world/ticks/TickPriority`).
const NORMAL: i32 = 0;
const HIGH: i32 = -1;

/// `ComparatorBlockEntity`'s `OutputSignal` NBT key.
const OUTPUT_SIGNAL: &str = "OutputSignal";

/// `state.getValue(MODE) == ComparatorMode.SUBTRACT`.
fn subtract(state: BlockState) -> bool {
    prop(state, "mode") == Some("subtract")
}

/// `ComparatorBlock.calculateOutputSignal` (`ComparatorBlock`).
fn calculate_output_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> i32 {
    let input = comparator_input_signal(world, pos, state);
    if input == 0 {
        return 0;
    }
    let side = alternate_signal(world, pos, state);
    if side > input {
        0
    } else if subtract(state) {
        input - side
    } else {
        input
    }
}

/// `ComparatorBlock.getInputSignal` (`ComparatorBlock`): the base input from the
/// back, or the analog reading of the block (or item frame) the comparator faces.
fn comparator_input_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> i32 {
    let base = input_signal(world, pos, state);
    let facing = prop(state, "facing").and_then(crate::blocks::dir::from_name).unwrap_or(crate::blocks::dir::NORTH);
    super::analog::comparator_input(world, pos, facing, base)
}

/// `ComparatorBlock.shouldTurnOn` (`ComparatorBlock`).
pub(super) fn should_turn_on(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let input = comparator_input_signal(world, pos, state);
    if input == 0 {
        return false;
    }
    let side = alternate_signal(world, pos, state);
    input > side || (input == side && !subtract(state))
}

/// The comparator's `ownSignal` (`DiodeBlock`) with
/// `ComparatorBlock.getOutputSignal` (`ComparatorBlock`): the stored
/// output while powered.
pub(super) fn own_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> i32 {
    if powered(state) {
        world.comparator_output_signal(pos)
    } else {
        0
    }
}

/// `ComparatorBlock.checkTickOnNeighbor` (`ComparatorBlock`).
pub(super) fn check_tick_on_neighbor(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if server.world_ticks().block_tick_will_run(pos, state.block()) {
        return;
    }
    let out = calculate_output_signal(&*server, pos, state);
    let old = server.comparator_output_signal(pos);
    if out != old || powered(state) != should_turn_on(&*server, pos, state) {
        let priority = if should_prioritize(&*server, pos, state) { HIGH } else { NORMAL };
        server.schedule_block_tick(pos, state.block(), DELAY, priority);
    }
}

/// `ComparatorBlockEntity.setOutputSignal`: writes `OutputSignal` into the block
/// entity at `pos`. A cell with no block entity keeps nothing, as the
/// `instanceof` guard in `refreshOutputState` does.
fn store_output_signal(server: &mut impl LevelAccess, pos: BlockPos, value: i32) {
    let world = server.world_mut();
    let Some(mut tag) = world.block_entity(pos).cloned() else {
        return;
    };
    tag.put_int(OUTPUT_SIGNAL, value);
    world.set_block_entity(pos, tag);
}

/// `ComparatorBlock.refreshOutputState` (`ComparatorBlock`).
fn refresh_output_state(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let out = calculate_output_signal(&*server, pos, state);
    let old = server.comparator_output_signal(pos);
    store_output_signal(server, pos, out);
    if old != out || !subtract(state) {
        let source_on = should_turn_on(&*server, pos, state);
        let is_on = powered(state);
        if is_on && !source_on {
            server.set_block(pos, set(state, "powered", "false"), 2);
        } else if !is_on && source_on {
            server.set_block(pos, set(state, "powered", "true"), 2);
        }
        update_neighbors_in_front(server, pos, state);
    }
}

/// `ComparatorBlock.tick` (`ComparatorBlock`).
pub(super) fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    refresh_output_state(server, pos, state);
}

/// `ComparatorBlock.useWithoutItem` (`ComparatorBlock`), past its
/// `mayBuild` check: `state.cycle(MODE)`, `setBlock(pos, state, 2)`, then
/// `refreshOutputState` while the cell is still a comparator. The click sound is
/// the server's (`COMPARATOR_CLICK`, see `gameplay/blocks.rs`).
pub(super) fn cycle_mode(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let cycled = set(state, "mode", if subtract(state) { "compare" } else { "subtract" });
    server.set_block(pos, cycled, 2);
    if server.get_block(pos).block().name() == "minecraft:comparator" {
        refresh_output_state(server, pos, cycled);
    }
}
