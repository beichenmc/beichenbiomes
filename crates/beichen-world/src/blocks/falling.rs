//! Falling blocks (`FallingBlock` + `FallingBlockEntity.fall`).

use super::connect::offset;
use super::{at, schedule_tick, set};
use crate::access::LevelAccess;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `FallingBlock.isFree`: air, fire, liquid, replaceable.
pub fn is_free(state: BlockState) -> bool {
    state.is_air()
        || matches!(state.block().name(), "minecraft:fire" | "minecraft:soul_fire")
        || state.physics().liquid
        || state.physics().replaceable
}

/// Whether `block` is an anvil variant that deals crush damage on landing.
#[inline]
pub fn is_anvil_block(block: Block) -> bool {
    matches!(
        block.name(),
        "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil"
    )
}

/// Vanilla falling-block damage parameters (`hurtsEntities`, `(damagePerDistance, maxDamage)`):
/// only anvils hurt entities by default (`2.0` per block fallen, max `40`); sand, red sand,
/// gravel, concrete powder, dragon egg, and suspicious sand/gravel deal no crush damage.
/// Pointed dripstone sets its own stalactite parameters in `dripstone.rs`.
#[inline]
pub fn falling_damage_for(block: Block) -> (bool, (f32, i32)) {
    if is_anvil_block(block) {
        (true, (2.0, 40))
    } else {
        (false, (0.0, 0))
    }
}

/// `FallingBlock.tick` → fall when free below and above min build height:
/// clear to the fluid-legacy block and push the spawn request (the entity
/// slice's falling-block tick performs the actual fall).
pub fn falling_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if pos.y < server.min_y() {
        return;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if !is_free(at(server, below)) {
        return;
    }
    let (hurt_entities, damage) = falling_damage_for(state.block());
    fall_column_cell(server, pos, state, hurt_entities, damage, false);
}

/// `ConcretePowderBlock` tick: `FallingBlock.tick` with the hardening checks
/// of `shouldSolidify` run first (placement already checked them; a powder
/// that gains a liquid neighbour converts through
/// `misc::concrete_powder_touch_liquid` in `neighborChanged`, so the tick only
/// has to fall).
pub fn concrete_powder_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if pos.y < server.min_y() || !is_free(at(server, below)) {
        return;
    }
    // `ConcretePowderBlock extends FallingBlock`: no `disableDrop()`
    // (that is `BrushableBlock` only), so the powder places on landing.
    fall_column_cell(server, pos, state, false, (0.0, 0), false);
}

/// `BrushableBlock.tick` (`BrushableBlock`): `checkReset` on the
/// block entity first (the `DUSTED` decay and its delay-2 reschedule), then,
/// when the cell below is free above the build floor, the fall with
/// `disableDrop()` (`cancel_drop`). The entity keeps the state the tick was
/// called with, so the decayed stage is not carried into the fall.
pub fn brushable_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let now = server.world_ticks().game_time();
    let (dusted, reschedule) = match server.world_mut().brushable_mut(pos) {
        Some(be) => be.check_reset(now),
        None => (None, false),
    };
    if let Some(stage) = dusted {
        let current = at(server, pos);
        server.set_block(pos, crate::brushable::with_dusted(current, stage), 3);
    }
    if reschedule {
        schedule_tick(server, pos, state.block(), crate::brushable::TICK_DELAY);
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if !is_free(at(server, below)) || pos.y < server.min_y() {
        return;
    }
    fall_column_cell(server, pos, state, false, (0.0, 0), true);
}

/// `FallingBlockEntity.fall(level, pos, state)`
/// (`FallingBlockEntity`): the de-waterlogged state goes to the
/// spawned entity, the cell is cleared to its fluid legacy.
/// `(hurt_entities, damage)` carries the `hurtsEntities`/
/// `fallDamagePerDistance`/`damageMax` entity fields
/// (`setHurtsEntities`): anvils set `(true, (2.0, 40))`, speleothem vein tips
/// set `(true, (size, 40))`, and non-damaging gravity blocks (sand, gravel,
/// concrete powder, dragon egg, suspicious sand/gravel) set `(false, (0.0, 0))`.
pub fn fall_column_cell(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    hurt_entities: bool,
    damage: (f32, i32),
    cancel_drop: bool,
) {
    let entity_state = if state.property("waterlogged").is_some() {
        set(state, "waterlogged", "false")
    } else {
        state
    };
    // `FallingBlockEntity.fall` (FallingBlockEntity): `level.setBlockAndUpdate(pos, fluid.createLegacyBlock())`
    // first, its neighbour updates included, then `addFreshEntity`. The removal comes first so the neighbour's own
    // side effects (a trapdoor's close sound) are ordered as vanilla's.
    // sand is never fluid-bearing; waterlogged rows leave water behind.
    let legacy = if state.physics().has_fluid {
        fluid_legacy(server, pos)
    } else {
        BlockState::AIR
    };
    server.set_block(pos, legacy, 3);
    crate::spawn::request_falling_block_params(server, pos, entity_state, hurt_entities, damage, cancel_drop);
}

/// Legacy fluid remnant under a removed block (mirrors `update.rs`
/// `legacy_block_for` without depending on its visibility).
fn fluid_legacy(server: &impl LevelAccess, pos: BlockPos) -> BlockState {
    let phys = at(server, pos).physics();
    let fluid_name = mc_data::registry::entry_name("minecraft:fluid", phys.fluid_type as i32);
    let block_name = match fluid_name {
        Some("minecraft:water" | "minecraft:flowing_water") => "minecraft:water",
        Some("minecraft:lava" | "minecraft:flowing_lava") => "minecraft:lava",
        _ => return BlockState::AIR,
    };
    let level = if phys.fluid_falling { 8 } else { 8 - phys.fluid_amount.min(8) };
    mc_data::block::state_from_name_and_props(block_name, &[("level", &level.to_string())])
        .unwrap_or(BlockState::AIR)
}

/// `FallingBlock.getDelayAfterPlace` (`FallingBlock`): 2, except
/// `DragonEggBlock.getDelayAfterPlace` (`DragonEggBlock`): 5.
pub fn delay_after_place(block: Block) -> i32 {
    if block.name() == "minecraft:dragon_egg" { 5 } else { 2 }
}

/// `FallingBlock.onPlace`/`updateShape` → schedule `getDelayAfterPlace`
/// (`FallingBlock`).
pub fn falling_shape(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    schedule_tick(server, pos, state.block(), delay_after_place(state.block()));
    state
}

/// True when `pos` is free for a spawn request to make sense (test helper).
#[allow(dead_code)]
pub fn would_fall(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    is_free(at(server, below))
}

/// Scaffold distance helper shared with `misc` (re-export).
pub fn scaffold_offset(pos: BlockPos, d: u8) -> BlockPos {
    offset(pos, d)
}
