//! `RedstoneTorchBlock` and `RedstoneWallTorchBlock` (26.3). The torch is the
//! inverse of its input: the standing torch reads the block it stands on, the
//! wall torch reads the wall it hangs on. A torch that flips eight times within
//! 60 game ticks burns out and stays dark for `RESTART_DELAY` ticks.
//! - `RedstoneTorchBlock.tick` and `neighborChanged`: the LIT flip.
//! - `isToggledTooFrequently`: the toggle history kept on `World`.
//! - `onPlace`, `notifyNeighbors`, `affectNeighborsAfterRemoval`:
//!   every torch write notifies the six cells around it.
//! - `RedstoneWallTorchBlock.hasNeighborSignal`: the input is the wall.
//! The output (`ownSignal`, `getSignal`) lives in `redstone.rs`; the support
//! (`canSurvive`, `updateShape`) lives in `attach.rs`.

use super::connect::offset;
use super::redstone::signal;
use super::{dir, prop, set};
use crate::access::{LevelAccess, ShapeContext};
use crate::neighbor;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `TickPriority.NORMAL`.
const NORMAL: i32 = 0;
/// `RedstoneTorchBlock.TOGGLE_DELAY`.
const TOGGLE_DELAY: i32 = 2;
/// `RedstoneTorchBlock.RESTART_DELAY`: the burnout pause.
const RESTART_DELAY: i32 = 160;
/// `RedstoneTorchBlock.RECENT_TOGGLE_TIMER`: the history window, in game ticks.
const RECENT_TOGGLE_TIMER: i64 = 60;
/// `RedstoneTorchBlock.MAX_RECENT_TOGGLES`.
const MAX_RECENT_TOGGLES: usize = 8;
/// `Block.UPDATE_ALL`, the flags of `setBlockAndUpdate`.
const UPDATE_ALL: u32 = 3;
/// `levelEvent(1502, pos, 0)`: the burnout event.
const BURNOUT_EVENT: i32 = 1502;

/// `RedstoneTorchBlock` or `RedstoneWallTorchBlock`.
pub fn is_torch(state: BlockState) -> bool {
    matches!(state.block().name(), "minecraft:redstone_torch" | "minecraft:redstone_wall_torch")
}

fn is_wall(state: BlockState) -> bool {
    state.block().name() == "minecraft:redstone_wall_torch"
}

fn lit(state: BlockState) -> bool {
    prop(state, "lit") == Some("true")
}

fn facing(state: BlockState) -> u8 {
    prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH)
}

/// `RedstoneTorchBlock.hasNeighborSignal` (`RedstoneTorchBlock`): the
/// block below. `RedstoneWallTorchBlock.hasNeighborSignal` (`RedstoneWallTorchBlock`):
/// the wall behind the torch, `pos.relative(FACING.opposite)`.
fn has_neighbor_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let input = if is_wall(state) { dir::opposite(facing(state)) } else { dir::DOWN };
    signal(world, offset(pos, input), input) > 0
}

/// `RedstoneTorchBlock.tick` (`RedstoneTorchBlock`).
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let neighbor_signal = has_neighbor_signal(&*server, pos, state);
    let now = server.world_ticks().game_time();
    // `while (gameTime - toggles.get(0).when > 60L) toggles.remove(0)`: the list is
    // oldest first, so the expired entries form a prefix.
    let toggles = &mut server.world_mut().torch_toggles;
    let expired = toggles.iter().take_while(|(_, when)| now - *when > RECENT_TOGGLE_TIMER).count();
    toggles.drain(..expired);
    if lit(state) {
        if neighbor_signal {
            server.set_block(pos, set(state, "lit", "false"), UPDATE_ALL);
            if toggled_too_frequently(server, pos, true) {
                server.broadcast_level_event_at(BURNOUT_EVENT, pos, 0);
                let block = server.get_block(pos).block();
                server.schedule_block_tick(pos, block, RESTART_DELAY, NORMAL);
            }
        }
    } else if !neighbor_signal && !toggled_too_frequently(server, pos, false) {
        server.set_block(pos, set(state, "lit", "true"), UPDATE_ALL);
    }
}

/// `RedstoneTorchBlock.neighborChanged` (`RedstoneTorchBlock`): when LIT
/// disagrees with the input, flip two ticks later, unless that tick already runs.
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if lit(state) == has_neighbor_signal(&*server, pos, state)
        && !server.world_ticks().block_tick_will_run(pos, state.block())
    {
        server.schedule_block_tick(pos, state.block(), TOGGLE_DELAY, NORMAL);
    }
}

/// `RedstoneTorchBlock.isToggledTooFrequently` (`RedstoneTorchBlock`).
/// `add` records this flip first; true once eight entries sit at `pos`.
fn toggled_too_frequently(server: &mut impl LevelAccess, pos: BlockPos, add: bool) -> bool {
    let now = server.world_ticks().game_time();
    let toggles = &mut server.world_mut().torch_toggles;
    if add {
        toggles.push((pos, now));
    }
    toggles.iter().filter(|(p, _)| *p == pos).count() >= MAX_RECENT_TOGGLES
}

/// `RedstoneTorchBlock.onPlace` (`RedstoneTorchBlock`).
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    notify_neighbors(server, pos, state.block());
}

/// `RedstoneTorchBlock.affectNeighborsAfterRemoval` (`RedstoneTorchBlock`):
/// nothing when the torch is moved by a piston.
pub fn affect_neighbors_after_removal(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    moved: bool,
) {
    if !moved {
        notify_neighbors(server, pos, state.block());
    }
}

/// `RedstoneTorchBlock.notifyNeighbors` (`RedstoneTorchBlock`): the six
/// cells around the torch each hear the torch as the source block.
fn notify_neighbors(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    for d in dir::ALL {
        neighbor::update_neighbors_at(server, offset(pos, d), block);
    }
}
