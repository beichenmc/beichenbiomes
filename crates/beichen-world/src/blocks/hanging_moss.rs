//! `HangingMossBlock` (`HangingMossBlock`),
//! the pale hanging moss that hangs from the underside of a block and grows down
//! on bone meal.
//!
//! Modelled:
//! - `canSurvive` / `canStayAtPosition`: the block above is a moss or
//!   attaches to the moss on its UP face (`MultifaceBlock.canAttachTo`,
//!   `MultifaceBlock`; full-face support as the vine arm in `misc.rs`);
//! - `updateShape`: a failed survival schedules the delay-1 tick, and
//!   `TIP` is recomputed from the block below;
//! - `tick`: a block that cannot stay is destroyed with drops;
//! - `isValidBonemealTarget` / `getTip` / `performBonemeal`: bone meal
//!   extends the column under its lowest moss, the new cell taking `TIP`.
//!
//! Not modelled: `animateTick`, the client-side idle sound.
//! Hanging moss declares no `randomTick`: growth is bone meal only.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::{LevelAccess, ShapeContext};
use crate::blocks::{at, dir, schedule_tick, set};

/// The block name this module models.
pub const PALE_HANGING_MOSS: &str = "minecraft:pale_hanging_moss";

/// `HangingMossBlock.canStayAtPosition`: the block above is moss, or
/// `MultifaceBlock.canAttachTo(above, DOWN)` — a sturdy DOWN face **or** a
/// full collision shape (leaves carry moss with an empty support shape).
pub fn can_stay(server: &impl ShapeContext, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let neighbour = at(server, above);
    neighbour.block().name() == PALE_HANGING_MOSS
        || crate::multiface::can_attach_to(server, above, dir::UP)
}

/// `HangingMossBlock.updateShape`: reschedule the survival tick when the
/// support is gone, and recompute `TIP` from the block below.
pub fn update_shape(server: &mut impl ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if !can_stay(server, pos) {
        schedule_tick(server, pos, state.block(), 1);
    }
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let tip = if below.block().name() == PALE_HANGING_MOSS { "false" } else { "true" };
    set(state, "tip", tip)
}

/// `HangingMossBlock.tick`: `destroyBlock(pos, true)` when it cannot stay.
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos) {
    if !can_stay(server, pos) {
        server.destroy_block(pos, true, None);
    }
}

/// `HangingMossBlock.getTip`: walk down through the moss column and
/// return the lowest moss cell.
pub fn lowest_moss(server: &impl ShapeContext, pos: BlockPos) -> BlockPos {
    let mut cursor = pos;
    loop {
        let below = BlockPos::new(cursor.x, cursor.y - 1, cursor.z);
        if at(server, below).block().name() != PALE_HANGING_MOSS {
            return cursor;
        }
        cursor = below;
    }
}

/// `HangingMossBlock.isValidBonemealTarget`: the cell under the lowest
/// moss is air (`canGrowInto`) and inside the build height.
pub fn valid_bonemeal_target(server: &impl ShapeContext, pos: BlockPos) -> bool {
    let low = lowest_moss(server, pos);
    let grow = BlockPos::new(low.x, low.y - 1, low.z);
    at(server, grow).is_air() && grow.y >= server.min_y() && grow.y < server.max_y()
}

/// `HangingMossBlock.performBonemeal`: the air cell under the lowest
/// moss becomes a moss with `TIP` set; the moss above loses its tip through its
/// neighbour update.
pub fn perform_bonemeal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let low = lowest_moss(server, pos);
    let grow = BlockPos::new(low.x, low.y - 1, low.z);
    if at(server, grow).is_air() {
        server.set_block(grow, set(state, "tip", "true"), crate::update::flags::UPDATE_ALL);
    }
}
