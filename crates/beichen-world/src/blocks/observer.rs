//! `ObserverBlock` (26.3): the 2-tick pulse fired by a change on the FACING face.
//! - `ObserverBlock.updateShape` / `startSignal`: a change on the FACING
//!   face arms a 2-tick block tick unless one is already queued;
//! - `tick`: toggles `POWERED` (flags 2), arms the off edge while turning on,
//!   and pulses the block behind (`updateNeighborsInFront`);
//! - `onPlace` / `affectNeighborsAfterRemoval`: a pulse still queued
//!   when the observer is replaced or removed sends the missing off-edge update.
//!   `getStateForPlacement` lives in `misc.rs` (`facing_nearest_direct_place`).
//! The output (`ownSignal`, `getSignal`) is in `redstone.rs`, the wire connection
//! (`shouldRedstoneWireConnectTo`) in `redstone_wire.rs`.

use super::{dir, diode, prop, set};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `TickPriority.NORMAL` (`world/ticks/TickPriority`).
const NORMAL: i32 = 0;

/// The pulse length: `scheduleTick(pos, this, 2)` (`ObserverBlock`).
const PULSE_TICKS: i32 = 2;

/// `instanceof ObserverBlock`.
pub fn is_observer(state: BlockState) -> bool {
    state.block().name() == "minecraft:observer"
}

/// `state.getValue(FACING)`.
fn facing(state: BlockState) -> u8 {
    prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::SOUTH)
}

fn powered(state: BlockState) -> bool {
    prop(state, "powered") == Some("true")
}

/// `ObserverBlock.tick` (`ObserverBlock`).
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if powered(state) {
        server.set_block(pos, set(state, "powered", "false"), 2);
    } else {
        server.set_block(pos, set(state, "powered", "true"), 2);
        server.schedule_block_tick(pos, state.block(), PULSE_TICKS, NORMAL);
    }
    diode::update_neighbors_in_front(server, pos, state);
}

/// `ObserverBlock.updateShape` (`ObserverBlock`): the shape is
/// unchanged; only the pulse is armed.
/// `ObserverBlock.startSignal` (`ObserverBlock`): a change on the
/// FACING face arms a 2-tick block tick unless one is already queued (the server side only; this runs on the
/// server's `ShapeContext`).
pub fn update_shape(server: &mut impl ShapeContext, pos: BlockPos, state: BlockState, dir_to_neighbor: u8) -> BlockState {
    if facing(state) == dir_to_neighbor && !powered(state) && !server.has_scheduled_block_tick(pos, state.block()) {
        server.schedule_block_tick(pos, state.block(), PULSE_TICKS, NORMAL);
    }
    state
}

/// `ObserverBlock.onPlace` (`ObserverBlock`): a powered observer that
/// arrives with no pending pulse drops its output (flags 18) and pulses the block behind.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, old: BlockState) {
    if state.block() != old.block() && powered(state) && !server.has_scheduled_block_tick(pos, state.block()) {
        let unpowered = set(state, "powered", "false");
        server.set_block(pos, unpowered, 18);
        diode::update_neighbors_in_front(server, pos, unpowered);
    }
}

/// `ObserverBlock.affectNeighborsAfterRemoval` (`ObserverBlock`): the
/// block behind hears the missing off edge when the observer goes mid-pulse.
pub fn affect_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if powered(state) && server.has_scheduled_block_tick(pos, state.block()) {
        diode::update_neighbors_in_front(server, pos, set(state, "powered", "false"));
    }
}
