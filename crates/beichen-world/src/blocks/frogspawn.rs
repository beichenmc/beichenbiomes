//! `FrogspawnBlock` — `FrogspawnBlock`.
//!
//! `onPlace` arms the hatch at `random.nextInt(3600, 12000)`
//! . `tick` destroys the spawn when it lost its support and
//! otherwise hatches: `destroyBlock(pos, false)`, `frogspawn.hatch` at 1.0/1.0,
//! then `random.nextInt(2, 6)` tadpoles at `y - 0.5` with two
//! `Mth.clamp(nextDouble, 0.2, 0.8)` XZ offsets and a `nextInt(1, 361)` yaw,
//! each `setPersistenceRequired()`.
//!
//! `canSurvive` / `mayPlaceOn`: the block below is in
//! `#minecraft:supports_frogspawn` either as a *fluid* (water, the fluid tag)
//! or as a block, and the cell above that base holds no fluid.
//! `updateShape` turns the spawn to air when the support is gone.
//! `entityInside` destroys the spawn under a falling block.

use super::schedule_tick;
use crate::access::LevelAccess;
use mc_data::math::BlockPos;

/// `FrogspawnBlock.MIN_TADPOLES_SPAWN`.
pub const MIN_TADPOLES_SPAWN: i32 = 2;
/// `FrogspawnBlock.MAX_TADPOLES_SPAWN`.
pub const MAX_TADPOLES_SPAWN: i32 = 5;
/// `FrogspawnBlock.DEFAULT_MIN_HATCH_TICK_DELAY`.
pub const DEFAULT_MIN_HATCH_TICK_DELAY: i32 = 3600;
/// `FrogspawnBlock.DEFAULT_MAX_HATCH_TICK_DELAY`.
pub const DEFAULT_MAX_HATCH_TICK_DELAY: i32 = 12000;
/// `FrogspawnBlock.getRandomTadpolePositionOffset`'s clamp bounds.
const TADPOLE_OFFSET_MIN: f64 = 0.20000000298023224;
const TADPOLE_OFFSET_MAX: f64 = 0.7999999970197678;

/// `FrogspawnBlock.mayPlaceOn`: the base cell carries a
/// `#minecraft:supports_frogspawn` fluid (water) or a block of that tag, and
/// the cell above the base is fluid-free.
pub fn may_place_on(server: &impl crate::access::ShapeContext, base: BlockPos) -> bool {
    let base_state = server.get_block(base);
    let block_support =
        mc_data::tags::block_contains("minecraft:supports_frogspawn", base_state.block().0);
    // The fluid half of the tag: `minecraft:supports_frogspawn` in the fluid
    // registry holds water (`tags.json`), and a water block IS the water
    // fluid's source cell in this port's block model.
    let fluid_support = base_state.block().name() == "minecraft:water"
        || mc_data::tags::block_contains("minecraft:supports_frogspawn", base_state.block().0);
    let above = server.get_block(BlockPos::new(base.x, base.y + 1, base.z));
    let above_empty_fluid = above.block().name() != "minecraft:water";
    (block_support || fluid_support) && above_empty_fluid
}

/// `FrogspawnBlock.canSurvive`.
pub fn can_survive(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    may_place_on(server, BlockPos::new(pos.x, pos.y - 1, pos.z))
}

/// `FrogspawnBlock.tick`.
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, _state: mc_data::block::BlockState) {
    if !can_survive(server, pos) {
        // `this.destroyBlock(level, pos)` → `level.destroyBlock(pos, false)`.
        server.destroy_block(pos, false, None);
        return;
    }
    hatch_frogspawn(server, pos);
}

/// `FrogspawnBlock.hatchFrogspawn`.
fn hatch_frogspawn(server: &mut impl LevelAccess, pos: BlockPos) {
    server.destroy_block(pos, false, None);
    server.broadcast_sound_at(pos, "minecraft:frogspawn.hatch", 1.0, 1.0);
    spawn_tadpoles(server, pos);
}

/// `FrogspawnBlock.spawnTadpoles`.
fn spawn_tadpoles(server: &mut impl LevelAccess, pos: BlockPos) {
    // `random.nextInt(2, 6)` — `RandomSource.nextInt(int origin, int bound)`.
    let count = next_int_between(server, MIN_TADPOLES_SPAWN, MAX_TADPOLES_SPAWN + 1);
    for _ in 1..=count {
        let x_offset = tadpole_offset(server);
        let z_offset = tadpole_offset(server);
        let yaw = next_int_between(server, 1, 361);
        server.push_spawn_request(crate::spawn::EntitySpawnRequest::TadpoleHatch {
            pos,
            x_offset,
            z_offset,
            yaw,
        });
    }
}

/// `getRandomTadpolePositionOffset`:
/// `Mth.clamp(random.nextDouble(), 0.2, 0.8)`.
fn tadpole_offset(server: &mut impl LevelAccess) -> f64 {
    let v = server.world_ticks_mut().random.next_double();
    v.clamp(TADPOLE_OFFSET_MIN, TADPOLE_OFFSET_MAX)
}

/// `RandomSource.nextInt(int origin, int bound)` — a uniform draw in
/// `[origin, bound)` (`origin + nextInt(bound - origin)`; the vanilla
/// implementation rejects a reversed range, which no caller here builds).
fn next_int_between(server: &mut impl LevelAccess, origin: i32, bound: i32) -> i32 {
    origin + server.world_ticks_mut().random.next_int_bound(bound - origin)
}

/// `FrogspawnBlock.onPlace`: `getFrogspawnHatchDelay(random)`.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos) {
    let delay = next_int_between(server, DEFAULT_MIN_HATCH_TICK_DELAY, DEFAULT_MAX_HATCH_TICK_DELAY);
    let block = server.get_block(pos).block();
    schedule_tick(server, pos, block, delay);
}

/// `FrogspawnBlock.entityInside`: a falling block destroys the
/// spawn — the falling-block arm (`Block.column(16, 0, 1.5)` is not sturdy, so
/// the block only touches it on landing).
pub fn falling_block_inside(server: &mut impl LevelAccess, pos: BlockPos) {
    if !can_survive(server, pos)
        || server.get_block(pos).block().name() != "minecraft:frogspawn"
    {
        return;
    }
    server.destroy_block(pos, false, None);
}
