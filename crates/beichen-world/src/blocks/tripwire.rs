//! Tripwire hook and string (26.3): `TripWireHookBlock` and `TripWireBlock`.
//!
//! The hook is a plain `Block` with `facing`, `powered`, `attached`; its state machine is
//! `calculateState` (`TripWireHookBlock`), run from the string's `updateSource`,
//! the hook's scheduled tick and `onRemoved`. The string carries the
//! `disarmed` flag and the four connection flags, and it pulses its hooks on placement and
//! removal (`TripWireBlock`).
//!
//! Entity triggering goes through `LevelAccess::entity_in_trigger_box`, which the server
//! answers with the entities that overlap the string.

use crate::access::LevelAccess;
use crate::blocks::{dir, prop, set};
use crate::game_event::{GameEvent, GameEventCtx};
use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos};

const HOOK: &str = "minecraft:tripwire_hook";
const STRING: &str = "minecraft:tripwire";
/// `WIRE_DIST_MAX` (`TripWireHookBlock`): the scan loops run `i < 42`.
const WIRE_LIMIT: usize = 42;
/// `RECHECK_PERIOD` (`TripWireHookBlock`, `TripWireBlock`).
const RECHECK_PERIOD: i32 = 10;

pub fn is_hook(state: BlockState) -> bool {
    state.block().name() == HOOK
}

pub fn is_string(state: BlockState) -> bool {
    state.block().name() == STRING
}

fn flag(state: BlockState, key: &str) -> bool {
    prop(state, key) == Some("true")
}

fn with_flag(state: BlockState, key: &str, on: bool) -> BlockState {
    set(state, key, if on { "true" } else { "false" })
}

fn facing(state: BlockState) -> Option<u8> {
    prop(state, "facing").and_then(dir::from_name)
}

/// `TripWireHookBlock.canSurvive` (`TripWireHookBlock`): the facing must be
/// horizontal, and the cell behind the hook (`pos.relative(facing.getOpposite())`) must have a sturdy face toward it.
pub fn hook_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let Some(d) = facing(state) else { return false };
    dir::is_horizontal(d) && super::sturdy(server, step(pos, dir::opposite(d), 1), d)
}

/// `pos.relative(d, n)` for `n` steps.
fn step(pos: BlockPos, d: u8, n: usize) -> BlockPos {
    let (sx, sy, sz) = dir::step(d);
    let k = n as i32;
    BlockPos::new(pos.x + sx * k, pos.y + sy * k, pos.z + sz * k)
}

/// `TripWireBlock.shouldConnectTo` (`TripWireBlock`): a hook connects
/// when it faces back toward `d`; a string connects to a string.
pub fn should_connect_to(neighbour: BlockState, d: u8) -> bool {
    if is_hook(neighbour) {
        facing(neighbour) == Some(dir::opposite(d))
    } else {
        is_string(neighbour)
    }
}

/// The connection property of a horizontal direction (`PROPERTY_BY_DIRECTION`).
fn connect_key(d: u8) -> &'static str {
    dir::name(d)
}

/// `TripWireBlock.updateShape` (`TripWireBlock`): a horizontal neighbour
/// change sets its connection flag; anything else leaves the state alone.
pub fn string_shape(state: BlockState, d: u8, neighbour: BlockState) -> BlockState {
    if dir::is_horizontal(d) {
        with_flag(state, connect_key(d), should_connect_to(neighbour, d))
    } else {
        state
    }
}

/// `TripWireBlock.getStateForPlacement` (`TripWireBlock`): the four connection flags from the neighbours.
pub fn string_place(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> BlockState {
    [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST].iter().fold(state, |st, &d| {
        let n = server.get_block(step(pos, d, 1));
        with_flag(st, connect_key(d), should_connect_to(n, d))
    })
}

/// `TripWireHookBlock.notifyNeighbors` (`TripWireHookBlock`): the hook
/// cell, then the cell in front of it, both notified.
fn notify_neighbors(server: &mut impl LevelAccess, block: Block, pos: BlockPos, d: u8) {
    let front = dir::opposite(d);
    crate::behavior::update_neighbors_at(server, pos, block);
    crate::behavior::update_neighbors_at(server, step(pos, front, 1), block);
}

/// `TripWireHookBlock.emitState` (`TripWireHookBlock`): one of the four transition sounds and events.
fn emit_state(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    attached: bool,
    powered: bool,
    was_attached: bool,
    was_powered: bool,
) {
    if powered && !was_powered {
        server.broadcast_sound_at(pos, "minecraft:block.tripwire.click_on", 0.4, 0.6);
        server.game_event_at(GameEvent::BLOCK_ACTIVATE, pos, GameEventCtx::default());
    } else if !powered && was_powered {
        server.broadcast_sound_at(pos, "minecraft:block.tripwire.click_off", 0.4, 0.5);
        server.game_event_at(GameEvent::BLOCK_DEACTIVATE, pos, GameEventCtx::default());
    } else if attached && !was_attached {
        server.broadcast_sound_at(pos, "minecraft:block.tripwire.attach", 0.4, 0.7);
        server.game_event_at(GameEvent::BLOCK_ATTACH, pos, GameEventCtx::default());
    } else if !attached && was_attached {
        // `1.2F / (level.getRandom().nextFloat() * 0.2F + 0.9F)` draws from `Level.random`.
        let r = server.world_ticks_mut().random.next_float();
        server.broadcast_sound_at(pos, "minecraft:block.tripwire.detach", 0.4, 1.2 / (r * 0.2 + 0.9));
        server.game_event_at(GameEvent::BLOCK_DETACH, pos, GameEventCtx::default());
    }
}

/// `TripWireHookBlock.calculateState` (`TripWireHookBlock`).
///
/// `wire_source` is the scan index of the string that changed (`-1` for none) and
/// `wire_source_state` its state as it will be after the change.
#[inline(always)]
pub fn calculate_state(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    being_destroyed: bool,
    can_update: bool,
    wire_source: i32,
    wire_source_state: Option<BlockState>,
) {
    calculate_state_dyn(server, pos, state, being_destroyed, can_update, wire_source, wire_source_state);
}

/// Non-generic core of [`calculate_state`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn calculate_state_dyn(
    mut server: &mut dyn LevelAccess,
    pos: BlockPos,
    state: BlockState,
    being_destroyed: bool,
    can_update: bool,
    wire_source: i32,
    wire_source_state: Option<BlockState>,
) {
    let server = &mut server;
    let Some(d) = facing(state) else { return };
    let was_attached = flag(state, "attached");
    let was_powered = flag(state, "powered");
    let block = state.block();
    let mut attached = !being_destroyed;
    let mut powered = false;
    let mut receiver_pos: usize = 0;
    let mut wire_states: [Option<BlockState>; WIRE_LIMIT] = [None; WIRE_LIMIT];

    for i in 1..WIRE_LIMIT {
        let test = step(pos, d, i);
        let mut wire = server.get_block(test);
        if is_hook(wire) {
            if facing(wire) == Some(dir::opposite(d)) {
                receiver_pos = i;
            }
            break;
        }
        if !is_string(wire) && i as i32 != wire_source {
            wire_states[i] = None;
            attached = false;
        } else {
            if i as i32 == wire_source {
                wire = wire_source_state.unwrap_or(wire);
            }
            let armed = !flag(wire, "disarmed");
            let wire_powered = flag(wire, "powered");
            powered |= armed && wire_powered;
            wire_states[i] = Some(wire);
            if i as i32 == wire_source {
                server.schedule_block_tick(pos, block, RECHECK_PERIOD, 0);
                attached &= armed;
            }
        }
    }

    attached &= receiver_pos > 1;
    powered &= attached;
    // `block.defaultBlockState().trySetValue(...)`: `facing` stays at the default (north).
    let new_state = with_flag(with_flag(block.default_state(), "attached", attached), "powered", powered);

    if receiver_pos > 0 {
        let test = step(pos, d, receiver_pos);
        let opposite = dir::opposite(d);
        server.set_block(test, set(new_state, "facing", dir::name(opposite)), 3);
        notify_neighbors(server, block, test, opposite);
        if !is_hook(server.get_block(pos)) {
            on_removed(*server, new_state, pos);
            return;
        }
        emit_state(server, test, attached, powered, was_attached, was_powered);
    }

    emit_state(server, pos, attached, powered, was_attached, was_powered);
    if !being_destroyed {
        server.set_block(pos, set(new_state, "facing", dir::name(d)), 3);
        if can_update {
            notify_neighbors(server, block, pos, d);
        }
    }

    if was_attached != attached {
        for i in 1..receiver_pos {
            if let Some(wire_data) = wire_states[i] {
                let at = step(pos, d, i);
                let at_state = server.get_block(at);
                if is_string(at_state) || is_hook(at_state) {
                    server.set_block(at, with_flag(wire_data, "attached", attached), 3);
                }
            }
        }
    }
}

/// `TripWireHookBlock.onRemoved` (`TripWireHookBlock`).
fn on_removed(mut server: &mut dyn LevelAccess, state: BlockState, pos: BlockPos) {
    let attached = flag(state, "attached");
    let powered = flag(state, "powered");
    if attached || powered {
        calculate_state_dyn(server, pos, state, true, false, -1, None);
    }
    if powered {
        if let Some(d) = facing(state) {
            let server = &mut server;
            notify_neighbors(server, state.block(), pos, d);
        }
    }
}

/// `TripWireHookBlock.tick` (`TripWireHookBlock`): recalculate with no source.
#[inline(always)]
pub fn hook_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    calculate_state_dyn(server, pos, state, false, true, -1, None);
}
/// `TripWireHookBlock.setPlacedBy` (`TripWireHookBlock`): recalculate with no
/// source and no neighbour notification.
#[inline(always)]
pub fn hook_placed_by(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    calculate_state_dyn(server, pos, state, false, false, -1, None);
}

/// `TripWireHookBlock.affectNeighborsAfterRemoval` (`TripWireHookBlock`): a removal that is not a
/// piston move runs `onRemoved`.
#[inline(always)]
pub fn hook_affect_after_removal(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, moved: bool) {
    if !moved {
        on_removed(server, old, pos);
    }
}

/// `TripWireBlock.updateSource` (`TripWireBlock`): walk south and west
/// from the string over strings, and recalculate the first hook that faces back at it.
fn update_source(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    for d in [dir::SOUTH, dir::WEST] {
        for i in 1..WIRE_LIMIT {
            let test = step(pos, d, i);
            let block = server.get_block(test);
            if is_hook(block) {
                if facing(block) == Some(dir::opposite(d)) {
                    calculate_state(server, test, block, false, true, i as i32, Some(state));
                }
                break;
            }
            if !is_string(block) {
                break;
            }
        }
    }
}

/// `TripWireBlock.onPlace` (`TripWireBlock`): a new string updates its hooks.
pub fn string_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    update_source(server, pos, state);
}

/// `TripWireBlock.affectNeighborsAfterRemoval` (`TripWireBlock`): a removed
/// string leaves its hooks as if it were still powered, unless the removal was a piston move.
pub fn string_affect_after_removal(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, moved: bool) {
    if !moved {
        update_source(server, pos, with_flag(old, "powered", true));
    }
}

/// The bounds of the string's outline shape moved to `pos` (`state.getShape(level,pos).bounds()`).
fn trigger_box(state: BlockState, pos: BlockPos) -> Aabb {
    let boxes = state.outline_shape();
    let mut min = [f64::MAX; 3];
    let mut max = [f64::MIN; 3];
    for b in boxes {
        min[0] = min[0].min(b.min_x);
        min[1] = min[1].min(b.min_y);
        min[2] = min[2].min(b.min_z);
        max[0] = max[0].max(b.max_x);
        max[1] = max[1].max(b.max_y);
        max[2] = max[2].max(b.max_z);
    }
    if boxes.is_empty() {
        return Aabb::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0).moved(pos.x as f64, pos.y as f64, pos.z as f64);
    }
    Aabb::new(min[0], min[1], min[2], max[0], max[1], max[2]).moved(pos.x as f64, pos.y as f64, pos.z as f64)
}

/// `TripWireBlock.checkPressed(level, pos)` (`TripWireBlock`): read the entities over the
/// string and apply the pressed state.
fn check_pressed(server: &mut impl LevelAccess, pos: BlockPos) {
    let state = server.get_block(pos);
    let should_be_pressed = server.entity_in_trigger_box(trigger_box(state, pos));
    check_pressed_with(server, pos, should_be_pressed);
}

/// `TripWireBlock.checkPressed(level, pos, entities)` (`TripWireBlock`) once the entity list is decided: the
/// `shouldBePressed` flag is given (an entity that does not ignore block triggers is inside).
fn check_pressed_with(server: &mut impl LevelAccess, pos: BlockPos, should_be_pressed: bool) {
    let state = server.get_block(pos);
    let was_pressed = flag(state, "powered");
    if should_be_pressed != was_pressed {
        let new_state = with_flag(state, "powered", should_be_pressed);
        server.set_block(pos, new_state, 3);
        update_source(server, pos, new_state);
    }
    if should_be_pressed {
        server.schedule_block_tick(pos, state.block(), RECHECK_PERIOD, 0);
    } else if was_pressed {
        server.schedule_block_tick(pos, state.block(), 1, 0);
    }
}

/// `TripWireBlock.tick` (`TripWireBlock`): a powered string re-reads its entities.
pub fn string_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    if flag(server.get_block(pos), "powered") {
        check_pressed(server, pos);
    }
}

/// `TripWireBlock.entityInside` (`TripWireBlock`): an entity inside an
/// unpowered string with no tick queued runs `checkPressed` with that entity in the list.
pub fn string_entity_inside(server: &mut impl LevelAccess, pos: BlockPos) {
    let state = server.get_block(pos);
    if !is_string(state)
        || flag(state, "powered")
        || crate::access::ShapeContext::has_scheduled_block_tick(server, pos, state.block())
    {
        return;
    }
    check_pressed_with(server, pos, true);
}
