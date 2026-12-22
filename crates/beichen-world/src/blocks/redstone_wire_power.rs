//! `DefaultRedstoneWireEvaluator` (26.3) and the `RedstoneWireBlock` hooks that drive
//! it. Ports `world/level/redstone/DefaultRedstoneWireEvaluator`,
//! `world/level/redstone/RedstoneWireEvaluator`, and the power, placement,
//! removal, corner-update and neighbour-changed methods of `block/RedstoneWireBlock`.

use std::cell::Cell;

use super::connect::offset;
use super::dir;
use super::redstone::best_neighbor_signal;
use super::redstone_wire::{self, is_wire, power, sides_of, wire_with_power_fast, HORIZONTAL};
use crate::access::{LevelAccess, ShapeContext};
use crate::neighbor;
use crate::state::LoadedChunk;
use crate::update::drop_block_resources;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};

/// Read-only 2×2 chunk-cached `ShapeContext` adapter over `&impl LevelAccess`.
/// Every `calculate_target_strength` call performs up to ~51 `get_block` reads
/// within Manhattan distance 2 (1–4 chunks); caching the resident `&LoadedChunk`
/// handles in a 4-slot stack array eliminates ~50 `FxHashMap` chunk lookups per wire.
struct CachedRedstoneView<'a, S: LevelAccess + ?Sized> {
    server: &'a S,
    slots: Cell<[(i32, i32, Option<&'a LoadedChunk>); 4]>,
    next_evict: Cell<u8>,
}

impl<'a, S: LevelAccess + ?Sized> CachedRedstoneView<'a, S> {
    #[inline]
    fn new(server: &'a S) -> Self {
        Self {
            server,
            slots: Cell::new([(i32::MIN, i32::MIN, None); 4]),
            next_evict: Cell::new(0),
        }
    }
}

impl<S: LevelAccess + ?Sized> ShapeContext for CachedRedstoneView<'_, S> {
    #[inline]
    fn behaviors(&self) -> &crate::blocks::BlockBehaviors {
        self.server.behaviors()
    }

    #[inline]
    fn get_block(&self, pos: BlockPos) -> BlockState {
        let cx = pos.x >> 4;
        let cz = pos.z >> 4;
        let mut slots = self.slots.get();
        for &(scx, scz, lc) in &slots {
            if scx == cx && scz == cz {
                return match lc {
                    Some(c) => c.chunk.get_block(BlockPos::new(pos.x & 15, pos.y, pos.z & 15)),
                    None => self.server.get_block(pos),
                };
            }
        }
        let lc = self.server.world().chunk(ChunkPos::new(cx, cz));
        let idx = (self.next_evict.get() & 3) as usize;
        self.next_evict.set(self.next_evict.get().wrapping_add(1));
        slots[idx] = (cx, cz, lc);
        self.slots.set(slots);
        match lc {
            Some(c) => c.chunk.get_block(BlockPos::new(pos.x & 15, pos.y, pos.z & 15)),
            None => self.server.get_block(pos),
        }
    }

    fn set_block(&mut self, _: BlockPos, _: BlockState, _: u32) -> Option<BlockState> {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn destroy_block(&mut self, _: BlockPos, _: bool, _: Option<crate::update::EntityId>) -> bool {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn schedule_block_tick(&mut self, _: BlockPos, _: Block, _: i32, _: i32) {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn schedule_fluid_tick(&mut self, _: BlockPos, _: crate::fluid::FluidKind, _: i32) {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn min_y(&self) -> i32 {
        self.server.min_y()
    }
    fn max_y(&self) -> i32 {
        self.server.max_y()
    }
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec {
        self.server.dimension_spec()
    }
    fn game_rng(&mut self) -> mc_random::GameRng {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> {
        None
    }
    fn gamerule_int(&self, rule: &str) -> i64 {
        self.server.gamerule_int(rule)
    }
    fn block_light_at(&self, pos: BlockPos) -> i32 {
        self.server.block_light_at(pos)
    }
    fn sky_light_at(&self, pos: BlockPos) -> i32 {
        self.server.sky_light_at(pos)
    }
    fn sky_darken(&self) -> i32 {
        self.server.sky_darken()
    }
    fn day_time(&self) -> i64 {
        self.server.day_time()
    }
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool {
        self.server.has_scheduled_block_tick(pos, block)
    }
    fn potent_sulfur_reset_countdown(&mut self, _: BlockPos) {
        unreachable!("CachedRedstoneView is read-only")
    }
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 {
        self.server.comparator_output_signal(pos)
    }
    fn has_analog_output(&self, state: BlockState) -> bool {
        self.server.has_analog_output(state)
    }
    fn analog_output_at(&self, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
        self.server.analog_output_at(pos, state, direction)
    }
    fn frame_analog_in_cell(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        self.server.frame_analog_in_cell(cell, facing)
    }
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool {
        self.server.cat_sitting_on_chest(pos)
    }
    fn chest_open_count(&self, pos: BlockPos) -> i32 {
        self.server.chest_open_count(pos)
    }
    fn jukebox_playing(&self, pos: BlockPos) -> bool {
        self.server.jukebox_playing(pos)
    }
    fn moving_piston_at(&self, pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        self.server.moving_piston_at(pos)
    }
}

/// `RedstoneWireEvaluator.getWireSignal` (`RedstoneWireEvaluator`):
/// `state.is(REDSTONE_WIRE) ? POWER : 0`.
#[inline(always)]
fn wire_signal(state: BlockState) -> i32 {
    if is_wire(state) { power(state) } else { 0 }
}

/// `RedstoneWireEvaluator.getIncomingWireSignal` (RedstoneWireEvaluator).
fn incoming_wire_signal(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    let above_conductor = world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    let mut ws = 0;
    for d in HORIZONTAL {
        let np = offset(pos, d);
        let ns = world.get_block(np);
        let ns_conductor = ns.physics().is_redstone_conductor;
        ws = ws.max(wire_signal(ns));
        if ns_conductor && !above_conductor {
            ws = ws.max(wire_signal(world.get_block(offset(np, dir::UP))));
        } else if !ns_conductor {
            ws = ws.max(wire_signal(world.get_block(offset(np, dir::DOWN))));
        }
    }
    (ws - 1).max(0)
}

/// `RedstoneWireEvaluator.calculateTargetStrength` (DefaultRedstoneWireEvaluator).
fn calculate_target_strength(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    // `RedstoneWireBlock.getBlockSignal` (RedstoneWireBlock) runs with
    // `shouldSignal` false, so wires contribute nothing here.
    let block_signal = best_neighbor_signal(world, pos, false);
    if block_signal == 15 {
        15
    } else {
        block_signal.max(incoming_wire_signal(world, pos))
    }
}

/// `Vec3i.hashCode` (Vec3i) bucket in a 16-slot `HashMap` (`HashMap.hash`
/// spreads it with `h ^ (h >>> 16)`).
fn hash_bucket(p: BlockPos) -> u32 {
    let h = p.y.wrapping_add(p.z.wrapping_mul(31)).wrapping_mul(31).wrapping_add(p.x) as u32;
    (h ^ (h >> 16)) & 15
}

/// Java `HashSet<BlockPos>` iteration order for the `toUpdate` set
/// (DefaultRedstoneWireEvaluator): `pos` then each `pos.relative(d)`,
/// iterated by bucket (all 7 cells are distinct by construction). Stack-allocated,
/// zero heap allocation.
#[inline]
fn java_hash_order(pos: BlockPos) -> [BlockPos; 7] {
    let mut set = [
        pos,
        offset(pos, dir::ALL[0]),
        offset(pos, dir::ALL[1]),
        offset(pos, dir::ALL[2]),
        offset(pos, dir::ALL[3]),
        offset(pos, dir::ALL[4]),
        offset(pos, dir::ALL[5]),
    ];
    // Stable insertion sort by Java HashMap bucket (7 elements).
    for i in 1..7 {
        let cur = set[i];
        let key = hash_bucket(cur);
        let mut j = i;
        while j > 0 && hash_bucket(set[j - 1]) > key {
            set[j] = set[j - 1];
            j -= 1;
        }
        set[j] = cur;
    }
    set
}

/// Fast `set(state, "power", target)` using the precomputed `WIRE_STATE_LUT`.
#[inline(always)]
pub(super) fn wire_with_power(state: BlockState, target: usize) -> BlockState {
    wire_with_power_fast(state, target)
}

/// `RedstoneWireBlock.updatePowerStrength` (`RedstoneWireBlock`):
/// the default-evaluator branch (line 274). The experimental-evaluator branch (lines 271-272, behind
/// `REDSTONE_EXPERIMENTS`) is not modelled.
/// `DefaultRedstoneWireEvaluator.updatePowerStrength` (`DefaultRedstoneWireEvaluator`).
/// The vanilla `skipShapeUpdates` argument is unused by the default evaluator and dropped.
pub(super) fn update_power_strength(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let target = {
        let view = CachedRedstoneView::new(&*server);
        calculate_target_strength(&view, pos)
    };
    // `if (state.getValue(POWER) != targetStrength)`: the write and the neighbour pulse run only on a change.
    // Pulsing on every call re-enters the wire and runs the chained-update budget dry (see the redstone
    // parity case that ended at count 1000017).
    if power(state) != target {
        if server.get_block(pos) == state {
            server.set_block(pos, wire_with_power(state, target as usize), 2);
        }
        let block = state.block();
        for p in java_hash_order(pos) {
            neighbor::update_neighbors_at(server, p, block);
        }
    }
}

/// `RedstoneWireBlock.checkCornerChangeAt` (RedstoneWireBlock).
fn check_corner_change_at(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    // `RedstoneWireBlock.checkCornerChangeAt` (RedstoneWireBlock): the whole pulse, the block's own and
    // the six faces, runs only when `pos` holds a wire. A non-wire `pos` pulses nothing.
    if is_wire(server.get_block(pos)) {
        neighbor::update_neighbors_at(server, pos, block);
        for d in dir::ALL {
            neighbor::update_neighbors_at(server, offset(pos, d), block);
        }
    }
}

/// `RedstoneWireBlock.updateNeighborsOfNeighboringWires` (RedstoneWireBlock).
pub(super) fn update_neighbors_of_neighboring_wires(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    for d in HORIZONTAL {
        check_corner_change_at(server, offset(pos, d), block);
    }
    for d in HORIZONTAL {
        let target = offset(pos, d);
        if server.get_block(target).physics().is_redstone_conductor {
            check_corner_change_at(server, offset(target, dir::UP), block);
        } else {
            check_corner_change_at(server, offset(target, dir::DOWN), block);
        }
    }
}

/// `RedstoneWireBlock.onPlace` (RedstoneWireBlock). The caller has already
/// checked `flags & UPDATE_SKIP_ON_PLACE`, the client side, and `old.block != state.block`
/// is re-checked here for the power update.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, old: BlockState) {
    let block = state.block();
    if old.block() != block {
        update_power_strength(server, pos, state);
    }
    for d in [dir::UP, dir::DOWN] {
        neighbor::update_neighbors_at(server, offset(pos, d), block);
    }
    update_neighbors_of_neighboring_wires(server, pos, block);
}

/// `RedstoneWireBlock.affectNeighborsAfterRemoval` (RedstoneWireBlock).
pub fn affect_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, moved: bool) {
    let block = state.block();
    if !moved {
        for d in dir::ALL {
            neighbor::update_neighbors_at(server, offset(pos, d), block);
        }
    }
    update_power_strength(server, pos, state);
    update_neighbors_of_neighboring_wires(server, pos, block);
}

/// `RedstoneWireBlock.neighborChanged` (RedstoneWireBlock) for the default
/// evaluator, where the `block != this || !useExperimentalEvaluator` gate is always true.
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if redstone_wire::can_survive(&*server, pos) {
        update_power_strength(server, pos, state);
    } else {
        // `dropResources(state, level, pos)` then `removeBlock(pos, false)`.
        drop_block_resources(server, pos, state, None);
        server.set_block(pos, BlockState::AIR, 3);
    }
}

/// `RedstoneWireBlock.updateIndirectNeighbourShapes` (RedstoneWireBlock).
pub fn update_indirect_neighbour_shapes(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, flags: u32) {
    let sides = sides_of(state);
    for d in HORIZONTAL {
        if !sides[d as usize].connected() {
            continue;
        }
        let side_pos = offset(pos, d);
        if is_wire(server.get_block(side_pos)) {
            continue;
        }
        let opposite = dir::opposite(d);
        for block_pos in [offset(side_pos, dir::DOWN), offset(side_pos, dir::UP)] {
            if !is_wire(server.get_block(block_pos)) {
                continue;
            }
            let neighbor_pos = offset(block_pos, opposite);
            let neighbor_state = server.get_block(neighbor_pos);
            neighbor::neighbor_shape_changed(server, opposite, block_pos, neighbor_pos, neighbor_state, flags);
        }
    }
}
