//! Block-behavior hooks invoked from `Server::set_block`
//! (`world::update`): vanilla's `onRemove`/`onPlace` (inside
//! `LevelChunk.setBlockState`), `updateNeighborsAt`, and
//! `updateNeighbourShapes` (the `executeShapeUpdate`/`updateOrDestroy`
//! `InstantNeighborUpdater` pass).
//!
//! Callers are the three `set_block` implementations (`crates/server/src/level.rs`,
//! `offline.rs`, `parity-probe`). Keep the signatures stable.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::access::LevelAccess;

/// `Block.affectNeighborsAfterRemoval(state, level, pos, movedByPiston)` dispatch: the
/// per-block overrides that run on the removed (old) state. `LevelChunk.setBlockState`
/// calls it under the neighbour/piston gate (`LevelChunk`); the moving-piston
/// `moveBlocks` pass calls it ungated with `moved = false` (`PistonBaseBlock`).
#[inline(always)]
pub fn affect_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, moved: bool) {
    affect_neighbors_after_removal_dyn(server, pos, old, moved);
}

/// Non-generic core of [`affect_neighbors_after_removal`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn affect_neighbors_after_removal_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, old: BlockState, moved: bool) {
    let server = &mut server;
    // `CopperGolemStatueBlock.affectNeighborsAfterRemoval` (`CopperGolemStatueBlock`):
    // the statue's output goes away with it, whatever moved it.
    if crate::blocks::copper_golem_statue::is_statue(old.block().name()) {
        update_neighbour_for_output_signal(server, pos, old.block());
    }
    // `Containers.updateNeighboursAfterDestroy` (`Containers`) from the
    // `affectNeighborsAfterRemoval` overrides of `DispenserBlock`,
    // `HopperBlock` and `CrafterBlock`: the comparators that read the
    // removed container see the zero. The dropper shares the dispenser's override.
    if matches!(
        old.block().name(),
        "minecraft:dispenser" | "minecraft:dropper" | "minecraft:hopper" | "minecraft:crafter"
    ) {
        update_neighbour_for_output_signal(server, pos, old.block());
    }
    // `BasePressurePlateBlock.affectNeighborsAfterRemoval` (BasePressurePlateBlock): a powered plate
    // (`getSignalForState > 0`) pulses its own cell, then the cell below it (`updateNeighbours`).
    if !moved && crate::blocks::misc::is_pressure_plate(old.block()) && crate::blocks::redstone::own_signal(old) > 0 {
        let block = old.block();
        crate::neighbor::update_neighbors_at(server, pos, block);
        crate::neighbor::update_neighbors_at(server, crate::neighbor::relative(pos, crate::blocks::dir::DOWN), block);
    }
    if crate::blocks::redstone_wire::is_wire(old) {
        crate::blocks::redstone_wire_power::affect_neighbors_after_removal(server, pos, old, moved);
    }
    // `DiodeBlock.affectNeighborsAfterRemoval` (`DiodeBlock`).
    if crate::blocks::diode::is_diode(old) {
        crate::blocks::diode::affect_neighbors_after_removal(server, pos, old, moved);
    }
    // `ObserverBlock.affectNeighborsAfterRemoval` (`ObserverBlock`).
    if crate::blocks::observer::is_observer(old) {
        crate::blocks::observer::affect_neighbors_after_removal(server, pos, old);
    }
    // `RedstoneTorchBlock.affectNeighborsAfterRemoval` (`RedstoneTorchBlock`).
    if crate::blocks::torch::is_torch(old) {
        crate::blocks::torch::affect_neighbors_after_removal(server, pos, old, moved);
    }
    // `PistonHeadBlock.affectNeighborsAfterRemoval` (`PistonHeadBlock`); it
    // ignores `movedByPiston`.
    if crate::blocks::piston::is_piston_head(old) {
        crate::blocks::piston::head_affect_after_removal(server, pos, old);
    }
    // `ShelfBlock.affectNeighborsAfterRemoval` (`ShelfBlock`).
    if crate::shelf::is_shelf(old.block().name()) {
        crate::shelf::on_neighbors_after_removal(server, pos, old);
    }
    // `BaseRailBlock.affectNeighborsAfterRemoval` (BaseRailBlock): a removed slope pulses the cell above
    // it; straight rails also pulse self and below. Only when no piston moved the block. The rail's removal through
    // `neighborChanged` (`BaseRailBlock.neighborChanged`, `removeBlock`) reaches this path, so its neighbours get the
    // pulse. Before this, only the piston's destroy pass ran it, and a rail that popped from a support change never
    // woke the rail beside it.
    if !moved && old.block().is_in_tag("minecraft:rails") {
        if let Some(shape) = old.property("shape") {
            if shape.starts_with("ascending_") {
                update_neighbors_at(server, BlockPos::new(pos.x, pos.y + 1, pos.z), old.block());
            }
        }
        if old.block().name() != "minecraft:rail" {
            update_neighbors_at(server, pos, old.block());
            update_neighbors_at(server, BlockPos::new(pos.x, pos.y - 1, pos.z), old.block());
        }
    }
    // `LeverBlock.affectNeighborsAfterRemoval` (LeverBlock) and `LeverBlock.updateNeighbours`
    // (LeverBlock): a powered lever removed without a piston pulses its own cell and the cell in front of
    // its attachment (`pos.relative(getConnectedDirection(state).getOpposite())`). Fluid replacement of a powered lever
    // reaches the source above through this pulse (`LiquidBlock.neighborChanged` schedules the source's tick).
    if !moved && old.block().name() == "minecraft:lever" && old.property("powered") == Some("true") {
        let connected = match old.property("face") {
            Some("ceiling") => crate::blocks::dir::DOWN,
            Some("floor") => crate::blocks::dir::UP,
            _ => old.property("facing").and_then(crate::blocks::dir::from_name).unwrap_or(crate::blocks::dir::NORTH),
        };
        let (dx, dy, dz) = crate::blocks::dir::step(crate::blocks::dir::opposite(connected));
        update_neighbors_at(server, pos, old.block());
        update_neighbors_at(server, BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz), old.block());
    }
    // `ButtonBlock.affectNeighborsAfterRemoval` (ButtonBlock): a powered button that leaves pulses its own
    // cell and the cell it is attached to (`updateNeighbours`, ButtonBlock), unless a piston moved it.
    if old.block().name().ends_with("_button") && !moved && old.property("powered") == Some("true") {
        let front = crate::blocks::dir::opposite(crate::blocks::attach::connected_dir(old));
        update_neighbors_at(server, pos, old.block());
        update_neighbors_at(server, crate::blocks::connect::offset(pos, front), old.block());
    }
    // `TripWireHookBlock.affectNeighborsAfterRemoval` and
    // `TripWireBlock.affectNeighborsAfterRemoval` (`:affectNeighborsAfterRemoval`).
    if crate::blocks::tripwire::is_hook(old) {
        crate::blocks::tripwire::hook_affect_after_removal(server, pos, old, moved);
    }
    if crate::blocks::tripwire::is_string(old) {
        crate::blocks::tripwire::string_affect_after_removal(server, pos, old, moved);
    }
}

/// The neighbour-removal and placement hooks for callers that have already
/// completed their data-only `World::set_block` write.
pub fn on_state_replaced(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    old: BlockState,
    new: BlockState,
    flags: u32,
) {
    notify_neighbors_after_replacement(server, pos, old, new, flags);
    if server.get_block(pos).block() == new.block() {
        on_block_placed(server, pos, old, new, flags);
    }
}

/// `LevelChunk`: after the old
/// block entity is gone, notify neighbours if the write flags request it.
pub fn notify_neighbors_after_replacement(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    old: BlockState,
    new: BlockState,
    flags: u32,
) {
    // `LevelChunk.setBlockState` (LevelChunk): `affectNeighborsAfterRemoval` on the old block when it
    // changes (`blockChanged`) or when the new block is a rail (`newBlock instanceof BaseRailBlock`), under a
    // neighbour-updating or piston write. A rail's shape or power change runs the rail's pulse on the old rail.
    let moved = flags & crate::update::flags::UPDATE_MOVE_BY_PISTON != 0;
    if (old.block() != new.block() || new.block().is_in_tag("minecraft:rails"))
        && (flags & crate::update::flags::UPDATE_NEIGHBORS != 0 || moved)
    {
        affect_neighbors_after_removal(server, pos, old, moved);
    }
}

/// `LevelChunk`: placement runs
/// before creating the new block entity, unless the caller passed flag 512.
#[inline(always)]
pub fn on_block_placed(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    old: BlockState,
    new: BlockState,
    flags: u32,
) {
    on_block_placed_dyn(server, pos, old, new, flags);
}

/// Non-generic core of [`on_block_placed`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn on_block_placed_dyn(
    mut server: &mut dyn LevelAccess,
    pos: BlockPos,
    old: BlockState,
    new: BlockState,
    flags: u32,
) {
    let server = &mut server;
    if flags & crate::update::flags::UPDATE_SKIP_ON_PLACE != 0 {
        return;
    }
    // `HopperBlock.onPlace` → `checkPoweredState` (`HopperBlock`).
    if old.block() != new.block() && new.block().name() == "minecraft:hopper" {
        crate::blocks::check_hopper_powered(server, pos, new);
    }
    // `PistonBaseBlock.onPlace` (`PistonBaseBlock`): a new base with no block
    // entity checks for an extend, the same as `neighborChanged` (`PistonBaseBlock`).
    if old.block() != new.block()
        && crate::blocks::piston::is_piston_base(new)
        && server.world().block_entity(pos).is_none()
    {
        crate::blocks::piston::check_if_extend(server, pos, new);
    }
    // W2 hook: `LiquidBlock.onPlace` / `FireBlock.onPlace` schedule the
    // first fluid/block tick (`LevelChunk.setBlockState` runs `onPlace`
    // after `onRemove`). W3 adds the remaining per-block `onPlace` bodies
    // below this dispatch without touching the W2 arms.
    match new.block().name() {
        "minecraft:water" | "minecraft:lava" => {
            crate::fluid::on_place(server, pos, new);
            return;
        }
        "minecraft:fire" | "minecraft:soul_fire" => {
            // `BaseFireBlock.onPlace` (`BaseFireBlock`) runs first: a fire placed in the overworld or the
            // nether tries to fill a nether portal frame around itself (the `!oldState.is(block)` gate, here
            // `old.block() != new.block()`), and pops itself when it cannot survive where it landed.
            if old.block() != new.block() {
                // `PortalCreateEvent` (CraftBukkit patch on `PortalShape.createPortalBlocks`):
                // checked inside `try_light_portal` ONLY AFTER a valid empty obsidian frame
                // is found, so stray fire (e.g. lava igniting air/wood) never fires false
                // portal-create events (`MH-075`). A lit portal skips the pop; `FireBlock.onPlace`
                // still schedules below.
                let lit = crate::portal::try_light_portal(server, pos);
                if !lit && !crate::fire::can_survive(server, new, pos) {
                    // `level.removeBlock(pos, false)` → `setBlock(air, 3)`.
                    server.set_block(pos, BlockState::AIR, 3);
                }
            }
            // `FireBlock.onPlace` (`FireBlock`) schedules the first tick after `super.onPlace`. Soul fire
            // has no `onPlace` of its own (`SoulFireBlock`), so it schedules nothing.
            if new.block().name() == "minecraft:fire" {
                crate::fire::on_place(server, pos, new);
            }
            return;
        }
        _ => {}
    }
    // `RedstoneWireBlock.onPlace` (RedstoneWireBlock), gated by
    // `LevelChunk` (`!clientSide && (flags & UPDATE_SKIP_ON_PLACE) == 0`).
    if old.block() != new.block() && crate::blocks::redstone_wire::is_wire(new) {
        crate::blocks::redstone_wire_power::on_place(server, pos, new, old);
    }
    // `DiodeBlock.onPlace` (`DiodeBlock`): no block-type gate, so a
    // same-block write (delay cycle, power toggle) reruns it, as in
    // `LevelChunk`.
    if crate::blocks::diode::is_diode(new) {
        crate::blocks::diode::on_place(server, pos, new);
    }
    // `ObserverBlock.onPlace` (`ObserverBlock`): the same hook as the diode
    // arm above; the observer's own `!is(oldBlock)` test is inside `on_place`.
    if crate::blocks::observer::is_observer(new) {
        crate::blocks::observer::on_place(server, pos, new, old);
    }
    // `RedstoneTorchBlock.onPlace` (`RedstoneTorchBlock`): no block-type gate, as
    // with the diode arm above.
    if crate::blocks::torch::is_torch(new) {
        crate::blocks::torch::on_place(server, pos, new);
    }
    // `TargetBlock.onPlace` (`TargetBlock`): a target whose block changed drops a
    // stored output (`setBlock(pos, state, 18)` = `UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`) unless
    // its reset tick is already queued.
    if old.block() != new.block() && new.block().name() == "minecraft:target" {
        crate::blocks::redstone::target_on_place(server, pos, new);
    }
    // Per-block `onPlace` bodies — `FallingBlock.onPlace` (delay-2 retick),
    // `LeavesBlock` distance, `ScaffoldingBlock`, farmland/path reticks,
    // `TntBlock.onPlace` (misc.rs). Liquid/fire are handled above so the
    // W2 arms stay the only callers of `fluid::on_place` / `fire::on_place`.
    crate::blocks::on_state_replaced_dyn(*server, pos, old, new);
}

/// `Level.updateNeighborsAt(pos, sourceBlock)` — the six-face
/// `CollectingNeighborUpdater` pulse (`neighbor::update_neighbors_at`):
/// `neighborChanged` on every adjacent block in `UPDATE_ORDER` (W, E, D, U,
/// N, S), each child pulse finishing before its sibling. `LiquidBlock.neighborChanged`
/// /`updateShape` schedule the fluid ticks that re-stabilize or dry up a flow,
/// so this pulse is what drains water after its source is picked up.
pub fn update_neighbors_at(server: &mut impl LevelAccess, pos: BlockPos, source_block: Block) {
    crate::neighbor::update_neighbors_at(server, pos, source_block);
}

/// `Level.setBlock`'s shape-update tail (Level): the direct
/// `state.updateNeighbourShapes` pass, queued as one `ShapeUpdate` per face in
/// `UPDATE_SHAPE_ORDER` (W, E, N, S, D, U; `BlockBehaviour`).
/// `flags` is already masked to `updateFlags & -34`; `recursion_left` is the
/// `updateLimit - 1` the caller passes, and 0 skips the pass.
pub fn update_neighbour_shapes(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    flags: u32,
    recursion_left: u32,
) {
    if recursion_left == 0 {
        return;
    }
    for d in crate::blocks::dir::UPDATE_SHAPE_ORDER {
        let neighbor = crate::neighbor::relative(pos, d);
        crate::neighbor::neighbor_shape_changed(
            server,
            crate::blocks::dir::opposite(d),
            neighbor,
            pos,
            state,
            flags,
        );
    }
}

/// `BlockState.updateIndirectNeighbourShapes` (Level). The only override in
/// vanilla 26.3 is `RedstoneWireBlock.updateIndirectNeighbourShapes` (`RedstoneWireBlock:
/// 204`); `BlockBehaviour` is the empty default. Pistons have none (grep of the
/// vanilla source), so no piston arm exists.
pub fn update_indirect_neighbour_shapes(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, flags: u32) {
    if crate::blocks::redstone_wire::is_wire(state) {
        crate::blocks::redstone_wire_power::update_indirect_neighbour_shapes(server, pos, state, flags);
    }
}



/// `BlockBehaviour.tick` dispatch — `ticks::dispatch_block_tick` forwards
/// every non-liquid/non-fire scheduled block tick here; the per-block
/// bodies live in `blocks::tick_scheduled` (falling/leaves/soil/scaffold +
/// the support-pop tick for torches/plants).
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    crate::blocks::tick_scheduled(server, pos, state);
}

/// `BlockState.randomTick` dispatch — reached only for blocks whose
/// `physics().randomly_ticking` flag is set (`ticks::tick_chunk` gates the
/// call), so the extra `classify` here is bounded by vanilla's
/// `isRandomlyTicking` set. Bodies: leaves decay, grass spread/decay.
pub fn random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    crate::blocks::tick_random(server, pos, state);
}

/// Generic `BlockState.canSurvive` — real support/shape dispatch
/// (`blocks::can_survive_state`); used by `fluid::pickup_fluid`
/// (un-waterlogging a `SimpleWaterloggedBlock`) and the placement path.
pub fn can_survive(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> bool {
    crate::blocks::can_survive_state(server, state, pos)
}

/// `Level.updateNeighbourForOutputSignal(pos, changedBlock)` (`Level`): a change
/// to an analog source at `pos` (an item frame's cell, a container, a jukebox) re-runs the
/// comparators it can reach: one horizontal step away, or two steps through a redstone
/// conductor. The comparator sees the change as a neighbour update from `pos`.
pub fn update_neighbour_for_output_signal(server: &mut impl LevelAccess, pos: BlockPos, changed: Block) {
    use crate::blocks::dir;
    for d in [dir::NORTH, dir::SOUTH, dir::WEST, dir::EAST] {
        let near = crate::neighbor::relative(pos, d);
        let state = server.get_block(near);
        if crate::blocks::diode::is_comparator(state) {
            crate::neighbor::neighbor_changed_with_state(server, near, state, pos, changed);
        } else if state.physics().is_redstone_conductor {
            let far = crate::neighbor::relative(near, d);
            let far_state = server.get_block(far);
            if crate::blocks::diode::is_comparator(far_state) {
                crate::neighbor::neighbor_changed_with_state(server, far, far_state, pos, changed);
            }
        }
    }
}

/// `BlockEntity.setChanged` (`BlockEntity`): a container's contents changed, so the
/// comparators that read it update. Vanilla runs this for any non-air block with a block entity.
pub fn block_entity_changed(server: &mut impl LevelAccess, pos: BlockPos) {
    let block = server.get_block(pos).block();
    if block.name() == "minecraft:air" {
        return;
    }
    update_neighbour_for_output_signal(server, pos, block);
}
