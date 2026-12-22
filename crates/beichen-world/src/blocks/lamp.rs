//! `RedstoneLampBlock` (26.3). The lamp is lit while any neighbour powers it.
//! - `getStateForPlacement`: LIT from the signal at the clicked cell.
//! - `neighborChanged`: when LIT disagrees with the signal, a lit lamp
//!   schedules its turn-off four ticks later, an unlit lamp lights at once.
//! - `tick`: a lit lamp with no signal goes dark.

use super::redstone::has_neighbor_signal;
use super::{prop, set};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `RedstoneLampBlock.neighborChanged`: `scheduleTick(pos, this, 4)`.
const OFF_DELAY: i32 = 4;
/// `TickPriority.NORMAL`.
const NORMAL: i32 = 0;
/// `setBlock(pos, state.cycle(LIT), 2)`: `Block.UPDATE_CLIENTS`.
const UPDATE_CLIENTS: u32 = 2;

/// `RedstoneLampBlock`.
pub fn is_lamp(state: BlockState) -> bool {
    state.block().name() == "minecraft:redstone_lamp"
}

fn lit(state: BlockState) -> bool {
    prop(state, "lit") == Some("true")
}

/// `RedstoneLampBlock.getStateForPlacement` (`RedstoneLampBlock`).
pub fn placement_state(world: &impl ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    set(state, "lit", if has_neighbor_signal(world, pos) { "true" } else { "false" })
}

/// `RedstoneLampBlock.neighborChanged` (`RedstoneLampBlock`).
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let powered = has_neighbor_signal(&*server, pos);
    if lit(state) != powered {
        if lit(state) {
            server.schedule_block_tick(pos, state.block(), OFF_DELAY, NORMAL);
        } else {
            server.set_block(pos, set(state, "lit", "true"), UPDATE_CLIENTS);
        }
    }
}

/// `RedstoneLampBlock.tick` (`RedstoneLampBlock`).
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if lit(state) && !has_neighbor_signal(&*server, pos) {
        server.set_block(pos, set(state, "lit", "false"), UPDATE_CLIENTS);
    }
}
