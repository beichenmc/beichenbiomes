//! Block-event queue: port of `ServerLevel.blockEvents` and `runBlockEvents`
//! (`ServerLevel`, 26.3).
//!
//! Piston triggers (`PistonBaseBlock.triggerEvent`) are queued here instead of
//! broadcast at once. `run_block_events` runs in the block-event window of the
//! tick, after the random ticks and before the block entities.
//! An event whose block no longer matches does nothing. An event whose chunk is
//! not block-ticking is kept for a later tick. A handled event is
//! broadcast to the clients.

use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::state::World;

/// `BlockEventData`: one queued block trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockEvent {
    pub pos: BlockPos,
    pub block: Block,
    pub b0: u8,
    pub b1: u8,
}

impl World {
    /// `ServerLevel.blockEvent`: queue the event unless an identical one is pending
    /// (vanilla keeps the events in a `Set`, O(1) via `block_event_set`).
    pub fn queue_block_event(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        let ev = BlockEvent { pos, block, b0, b1 };
        if self.block_event_set.insert(ev) {
            self.block_event_queue.push_back(ev);
        }
    }
}

/// `ServerLevel.runBlockEvents`. Events queued while the run is
/// in progress are handled in the same run.
pub fn run_block_events(server: &mut impl LevelAccess) {
    run_block_events_where(server, |world, chunk| world.should_tick_blocks_at(chunk));
}

/// [`run_block_events`] with every chunk block-ticking, for the offline harnesses:
/// the oracle's level overrides `Level.shouldTickBlocksAt` to true, as
/// `ticks::tick_scheduled_unfiltered` does for the scheduled ticks.
pub fn run_block_events_unfiltered(server: &mut impl LevelAccess) {
    run_block_events_where(server, |_, _| true);
}

fn run_block_events_where(server: &mut impl LevelAccess, ticking: impl Fn(&World, ChunkPos) -> bool) {
    let mut rescheduled = Vec::new();
    while let Some(ev) = {
        let w = server.world_mut();
        let ev = w.block_event_queue.pop_front();
        if let Some(e) = ev {
            w.block_event_set.remove(&e);
        }
        ev
    } {
        let chunk = ChunkPos::new(ev.pos.x >> 4, ev.pos.z >> 4);
        if !ticking(server.world(), chunk) {
            rescheduled.push(ev);
            continue;
        }
        if do_block_event(server, ev) {
            server.broadcast_block_event_at(ev.pos, ev.b0, ev.b1, ev.block);
        }
    }
    // `runBlockEvents` re-adds the rescheduled events after the loop.
    for ev in rescheduled {
        server.world_mut().queue_block_event(ev.pos, ev.b0, ev.b1, ev.block);
    }
}

/// `ServerLevel.doBlockEvent` (`ServerLevel`): the block at the event's position runs its `triggerEvent`
/// while it is still the event's block. A note block plays its note here (`NoteBlock.triggerEvent`).
fn do_block_event(server: &mut impl LevelAccess, ev: BlockEvent) -> bool {
    if crate::note_block::is_note_block(ev.block.name()) {
        let state = server.get_block(ev.pos);
        return state.block() == ev.block && crate::note_block::trigger_event(server, ev.pos, state);
    }
    if ev.block.name() == "minecraft:bell" {
        return server.get_block(ev.pos).block() == ev.block && ev.b0 == 1;
    }
    crate::blocks::piston::do_block_event(server, ev.pos, ev.b0, ev.b1, ev.block)
}

/// `ServerLevel.handlingTick` (`ServerLevel`), the flag that
/// `checkIfExtend` reads through `ServerLevel.isHandlingTick`.
pub fn set_handling_tick(server: &mut impl LevelAccess, handling: bool) {
    server.world_mut().handling_tick = handling;
}
