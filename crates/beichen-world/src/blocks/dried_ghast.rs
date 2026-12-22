//! `DriedGhastBlock` — `DriedGhastBlock`.
//!
//! Modelled:
//! - placement: `getStateForPlacement` faces the placer
//!   (`FacingOpposite`, `blocks/mod.rs`) and waterlogs from the replaced fluid
//!   (the generic `waterlog`);
//! - `updateShape`: a waterlogged block reschedules the water tick;
//! - `tick` and `tickWaterlogged`: a dry block with
//!   hydration above 0 loses one level; a waterlogged block gains one level per
//!   tick until `MAX_HYDRATION_LEVEL`, then `spawnGhastling`
//!    removes the block and spawns a baby happy ghast;
//! - `randomTick`: a hydrated or waterlogged block arms the
//!   `HYDRATION_TICK_DELAY` tick unless one is already pending;
//! - `placeLiquid` and `setPlacedBy`: the placement
//!   sounds (`waterlog_container` in `fluid.rs` calls [`place_liquid`]).
//!
//! Documented omission: `animateTick` is client-side ambient
//! audio and particles; the server sends neither.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::access::{LevelAccess, ShapeContext};
use crate::blocks::{prop, schedule_tick, set};
use crate::fluid::FluidKind;
use crate::game_event::{GameEvent, GameEventCtx};
use crate::spawn::EntitySpawnRequest;

/// `DriedGhastBlock.MAX_HYDRATION_LEVEL` (`DriedGhastBlock`).
pub const MAX_HYDRATION_LEVEL: i32 = 3;
/// `DriedGhastBlock.HYDRATION_TICK_DELAY` (`DriedGhastBlock`).
pub const HYDRATION_TICK_DELAY: i32 = 5000;

/// The `hydration` property (`BlockStateProperties.DRIED_GHAST_HYDRATION_LEVELS`).
pub fn hydration_level(state: BlockState) -> i32 {
    prop(state, "hydration").and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn waterlogged(state: BlockState) -> bool {
    prop(state, "waterlogged") == Some("true")
}

/// `DriedGhastBlock.updateShape`: a waterlogged block reschedules
/// its water tick; the shape is otherwise unchanged (the default
/// `HorizontalDirectionalBlock.updateShape` keeps the state).
pub fn update_shape(server: &mut impl ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if waterlogged(state) {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), FluidKind::WATER);
        server.schedule_fluid_tick(pos, FluidKind::WATER, delay);
    }
    state
}

/// `DriedGhastBlock.tick`.
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if waterlogged(state) {
        tick_waterlogged(server, pos, state);
        return;
    }
    let hydration = hydration_level(state);
    if hydration > 0 {
        server.set_block(pos, set(state, "hydration", &(hydration - 1).to_string()), 2);
        server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of_state(Some(state)));
    }
}

/// `DriedGhastBlock.tickWaterlogged`.
fn tick_waterlogged(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let hydration = hydration_level(state);
    if hydration != MAX_HYDRATION_LEVEL {
        server.broadcast_sound_at(pos, "minecraft:block.dried_ghast.transition", 1.0, 1.0);
        server.set_block(pos, set(state, "hydration", &(hydration + 1).to_string()), 2);
        server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of_state(Some(state)));
    } else {
        spawn_ghastling(server, pos, state);
    }
}

/// `DriedGhastBlock.spawnGhastling`: `removeBlock(pos, false)`
/// leaves the cell's water source (the block is waterlogged here), then the
/// baby happy ghast spawns at the bottom centre with the block's yaw
/// (`Direction.getYRot`, south 0, west 90, north 180, east 270) and plays
/// `entity.ghastling.spawn`. The spawn itself is drained by the host
/// (`world::spawn::drain_spawn_requests`).
fn spawn_ghastling(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let water = Block::from_name("minecraft:water").expect("minecraft:water").default_state();
    server.set_block(pos, water, crate::update::flags::UPDATE_ALL);
    let yaw = match prop(state, "facing") {
        Some("west") => 90.0,
        Some("north") => 180.0,
        Some("east") => 270.0,
        _ => 0.0,
    };
    server.push_spawn_request(EntitySpawnRequest::GhastlingHatch { pos, yaw });
    server.broadcast_sound_at(pos, "minecraft:entity.ghastling.spawn", 1.0, 1.0);
}

/// `DriedGhastBlock.randomTick`.
pub fn random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if (waterlogged(state) || hydration_level(state) > 0) && !server.has_scheduled_block_tick(pos, state.block()) {
        schedule_tick(server, pos, state.block(), HYDRATION_TICK_DELAY);
    }
}

/// `DriedGhastBlock.placeLiquid`, the sound half: the water that
/// waterlogged the block (`fluid::waterlog_container`) plays
/// `block.dried_ghast.place_in_water`.
pub fn place_liquid(server: &mut impl LevelAccess, pos: BlockPos) {
    server.broadcast_sound_at(pos, "minecraft:block.dried_ghast.place_in_water", 1.0, 1.0);
}

/// `DriedGhastBlock.setPlacedBy`: the placement sound depends on
/// the waterlogged state the placement produced.
pub fn placed_by(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let sound = if waterlogged(state) {
        "minecraft:block.dried_ghast.place_in_water"
    } else {
        "minecraft:block.dried_ghast.place"
    };
    server.broadcast_sound_at(pos, sound, 1.0, 1.0);
}
