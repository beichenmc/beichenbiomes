//! `ShelfMushroomBlock` (`ShelfMushroomBlock`).
//!
//! Modelled:
//! - `getStateForPlacement`: the first horizontal direction in the
//!   placer's nearest-looking order whose `FACING` (the opposite of that
//!   direction) survives; `None` when no side does;
//! - `canSurvive`: the support cell `pos.relative(facing.getOpposite())`
//!   must have a full sturdy face towards `facing`;
//! - `updateShape`: losing the FACING support turns the block to air
//!   (the neighbour direction is checked against `facing.getOpposite()`).
//!
//! Bonemeal (`isValidBonemealTarget`, `performBonemeal`) is
//! wired in `server/src/gameplay/bonemeal.rs`. Pathfindability is registry data
//! (`pathfindable_land`), so `isPathfindable` needs no port here.
//!
//! Documented omission: `bounceOn` plays `SHELF_MUSHROOM_BOUNCE` for a
//! non-item, non-TNT entity landing on it. The port has no `Block.bounceOn`/restitution
//! hook (`Block`), so the bounce and its sound are not performed.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::ShapeContext;
use crate::blocks::{connect::offset, dir, prop, set, sturdy};

pub const SHELF_MUSHROOM: &str = "minecraft:shelf_mushroom";

/// `HorizontalDirectionalBlock.FACING` of the state (`ShelfMushroomBlock`).
fn facing(state: BlockState) -> u8 {
    prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH)
}

/// `ShelfMushroomBlock.getStateForPlacement`: iterate
/// `getNearestLookingDirections()` and keep the first horizontal direction whose
/// `FACING` (its opposite) survives.
pub fn placement_state(
    server: &impl ShapeContext,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    x_rot: f32,
) -> Option<BlockState> {
    for d in dir::ordered_by_nearest(yaw, x_rot) {
        if !dir::is_horizontal(d) {
            continue;
        }
        let st = set(me, "facing", dir::name(dir::opposite(d)));
        if can_survive(server, st, pos) {
            return Some(st);
        }
    }
    None
}

/// `ShelfMushroomBlock.canSurvive`.
pub fn can_survive(server: &impl ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let f = facing(state);
    sturdy(server, offset(pos, dir::opposite(f)), f)
}

/// `ShelfMushroomBlock.updateShape`: the FACING support lost → air.
pub fn update_shape(
    server: &impl ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    if dir_to_neighbor == dir::opposite(facing(state)) && !can_survive(server, state, pos) {
        BlockState::AIR
    } else {
        state
    }
}
