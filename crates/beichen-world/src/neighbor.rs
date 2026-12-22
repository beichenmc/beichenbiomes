//! `redstone/CollectingNeighborUpdater` (26.3) — the per-level queue
//! behind `Level.updateNeighborsAt` and `Level.neighborShapeChanged`.
//!
//! Vanilla never recurses into a neighbour pulse. `addAndRun` pushes each
//! update onto `stack`, or onto `addedThisLayer` while a pulse is already
//! running, and `runUpdates` drains the stack depth-first: the children of an
//! update finish before its siblings, and a multi-face pulse resumes after
//! each child layer. Redstone power and shape propagation depend on that
//! order, so the port keeps the same data structure.
//!
//! The queue lives in the level (`LevelAccess::neighbor_queue`). Each step
//! runs against the caller's `LevelAccess`, so a `set_block` issued inside a
//! step enqueues into the same queue instead of recursing.
//!
//! Deviation: vanilla threads `updateLimit` through `setBlock`. The Rust
//! `LevelAccess::set_block` does not take a limit, so the chain budget here is
//! only `max-chained-neighbor-updates` (`MAX_CHAINED_NEIGHBOR_UPDATES`).

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use tracing::error;

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::update::flags;

/// `DedicatedServerProperties` — default `max-chained-neighbor-updates`.
/// `Level` passes it to `CollectingNeighborUpdater`.
const MAX_CHAINED_NEIGHBOR_UPDATES: u32 = 1_000_000;

#[derive(Clone, Copy)]
enum Update {
    /// `CollectingNeighborUpdater.ShapeUpdate`: `updateShape` of `pos` against
    /// the neighbour `neighbor_pos` (state `neighbor_state`), which lies in
    /// `direction` from `pos`.
    Shape {
        direction: u8,
        pos: BlockPos,
        neighbor_pos: BlockPos,
        neighbor_state: BlockState,
        flags: u32,
    },
    /// `CollectingNeighborUpdater.MultiNeighborUpdate`: `neighborChanged` on
    /// the six faces of `source`, in `UPDATE_ORDER`, passing over `skip` when
    /// set (`updateNeighborsAtExceptFromFacing`). `next` is the index of the
    /// next face in `UPDATE_ORDER`.
    Multi {
        source: BlockPos,
        block: Block,
        next: usize,
        skip: Option<u8>,
    },
    /// `SimpleNeighborUpdate`: `neighborChanged` on `pos`, reporting the
    /// changed block at `source`. The state at `pos` is read when it runs.
    Single {
        pos: BlockPos,
        source: BlockPos,
        block: Block,
    },
    /// `FullNeighborUpdate` (CollectingNeighborUpdater): `neighborChanged` on `pos` with the state captured
    /// when it was queued (`Level.neighborChanged(state, pos, …)`, Level). The state is not re-read.
    Full {
        pos: BlockPos,
        state: BlockState,
        source: BlockPos,
        block: Block,
    },
}

/// `CollectingNeighborUpdater.stack`, `addedThisLayer` and `count`.
#[derive(Default)]
pub struct NeighborQueue {
    /// Pending updates; the top (last element) runs next.
    stack: Vec<Update>,
    /// Updates queued by the step that is currently running.
    added: Vec<Update>,
    /// `count`: `addAndRun` calls since the outermost run started.
    count: u32,
}

/// `Level.updateNeighborsAt(pos, sourceBlock)` →
/// `CollectingNeighborUpdater.updateNeighborsAtExceptFromFacing(pos, block, null, null)`.
pub fn update_neighbors_at(level: &mut impl LevelAccess, source: BlockPos, block: Block) {
    add_and_run(level, Update::Multi { source, block, next: 0, skip: None });
}

/// `Level.updateNeighborsAtExceptFromFacing(pos, block, skipFace)` →
/// `CollectingNeighborUpdater`: the six-face pulse of `source` minus `skip`.
pub fn update_neighbors_at_except_from_facing(
    level: &mut impl LevelAccess,
    source: BlockPos,
    block: Block,
    skip: u8,
) {
    add_and_run(level, Update::Multi { source, block, next: 0, skip: Some(skip) });
}

/// `Level.neighborChanged(pos, block, orientation)` → `SimpleNeighborUpdate`:
/// `neighborChanged` on `pos` with the changed block at `source`.
pub fn neighbor_changed(level: &mut impl LevelAccess, pos: BlockPos, source: BlockPos, block: Block) {
    add_and_run(level, Update::Single { pos, source, block });
}

/// `Level.neighborChanged(state, pos, block, …)` → `FullNeighborUpdate` (CollectingNeighborUpdater): the
/// caller's `state` is the one the update runs with, even if `pos` changes before it runs.
pub fn neighbor_changed_with_state(level: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: BlockPos, block: Block) {
    add_and_run(level, Update::Full { pos, state, source, block });
}

/// `Level.neighborShapeChanged` → `CollectingNeighborUpdater.shapeUpdate`.
/// `pos` is the block whose shape is recomputed; `neighbor_pos` is the changed
/// block, which sits in `direction` from `pos`.
pub fn neighbor_shape_changed(
    level: &mut impl LevelAccess,
    direction: u8,
    pos: BlockPos,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
    update_flags: u32,
) {
    add_and_run(
        level,
        Update::Shape {
            direction,
            pos,
            neighbor_pos,
            neighbor_state,
            flags: update_flags,
        },
    );
}

/// `CollectingNeighborUpdater.addAndRun`.
fn add_and_run(level: &mut impl LevelAccess, update: Update) {
    let queue = level.neighbor_queue();
    let running = queue.count > 0;
    let too_many = queue.count >= MAX_CHAINED_NEIGHBOR_UPDATES;
    queue.count += 1;
    if !too_many {
        if running {
            queue.added.push(update);
        } else {
            queue.stack.push(update);
        }
    } else if queue.count - 1 == MAX_CHAINED_NEIGHBOR_UPDATES {
        error!("Too many chained neighbor updates. Skipping further updates.");
    }
    if !running {
        run_updates(level);
    }
}

/// `CollectingNeighborUpdater.runUpdates`: drain the stack, flushing
/// `addedThisLayer` in reverse so the first-queued child runs first.
fn run_updates(level: &mut impl LevelAccess) {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::Neighbors);
    loop {
        let queue = level.neighbor_queue();
        while let Some(update) = queue.added.pop() {
            queue.stack.push(update);
        }
        let Some(mut top) = queue.stack.pop() else {
            break;
        };
        // The top stays in place while `runNext` queues children; it is popped
        // once `runNext` reports it has nothing left.
        loop {
            let more = run_next(level, &mut top);
            if !more {
                break;
            }
            let queue = level.neighbor_queue();
            if !queue.added.is_empty() {
                queue.stack.push(top);
                break;
            }
        }
    }
    let queue = level.neighbor_queue();
    queue.stack.clear();
    queue.added.clear();
    queue.count = 0;
}

/// `NeighborUpdates.runNext`: one step of an update. Returns `true` while the
/// update has more steps to run.
fn run_next(level: &mut impl LevelAccess, update: &mut Update) -> bool {
    match update {
        Update::Shape {
            direction,
            pos,
            neighbor_pos,
            neighbor_state,
            flags,
        } => {
            execute_shape_update(level, *direction, *pos, *neighbor_pos, *neighbor_state, *flags);
            false
        }
        Update::Multi {
            source,
            block,
            next,
            skip,
        } => {
            let face = dir::UPDATE_ORDER[*next];
            *next += 1;
            // `MultiNeighborUpdate.runNext`: the skip face is passed over.
            if Some(face) != *skip {
                let neighbor = relative(*source, face);
                let state = level.get_block(neighbor);
                // `NeighborUpdater.executeUpdate` → `handleNeighborChanged`.
                crate::blocks::on_neighbor_changed(level, neighbor, state, *source, *block);
            }
            *next < dir::UPDATE_ORDER.len()
        }
        Update::Full { pos, state, source, block } => {
            crate::blocks::on_neighbor_changed(level, *pos, *state, *source, *block);
            false
        }
        Update::Single { pos, source, block } => {
            // `SimpleNeighborUpdate.runNext`: the state at `pos` is read now.
            let state = level.get_block(*pos);
            crate::blocks::on_neighbor_changed(level, *pos, state, *source, *block);
            false
        }
    }
}

/// `NeighborUpdater.executeShapeUpdate` (26.3): skip redstone wire when the
/// caller set `UPDATE_SKIP_SHAPE_UPDATE_ON_WIRE`, then `updateShape` +
/// `Block.updateOrDestroy`.
fn execute_shape_update(
    level: &mut impl LevelAccess,
    direction: u8,
    pos: BlockPos,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
    update_flags: u32,
) {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::Shape);
    let current = level.get_block(pos);
    if update_flags & flags::UPDATE_SKIP_SHAPE_UPDATE_ON_WIRE != 0
        && crate::blocks::redstone_wire::is_wire(current)
    {
        return;
    }
    // `updateShape` on air is the identity; the air skip keeps the queue
    // from calling into block bodies for empty cells.
    if current.is_air() {
        return;
    }
    let next = crate::blocks::update_shape(level, pos, current, direction, neighbor_pos, neighbor_state);
    update_or_destroy(level, current, next, pos, update_flags);
}

/// `Block.updateOrDestroy` (`Block`): air pops the block through
/// `destroyBlock(pos, (flags & 32) == 0)`, anything else goes through
/// `setBlock(pos, next, flags & -33)`.
pub(crate) fn update_or_destroy(
    level: &mut impl LevelAccess,
    current: BlockState,
    next: BlockState,
    pos: BlockPos,
    update_flags: u32,
) {
    if next == current {
        return;
    }
    if next.is_air() {
        level.destroy_block(pos, update_flags & flags::UPDATE_SUPPRESS_DROPS == 0, None);
    } else {
        level.set_block(pos, next, update_flags & !flags::UPDATE_SUPPRESS_DROPS);
    }
}

/// `BlockPos.relative(Direction)`.
pub fn relative(pos: BlockPos, direction: u8) -> BlockPos {
    let (dx, dy, dz) = dir::step(direction);
    BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)
}
