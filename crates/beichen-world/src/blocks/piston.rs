//! Piston base and head (26.3). Ports `PistonBaseBlock`,
//! `PistonHeadBlock`, and `MovingPistonBlock` under
//! `world/level/block/piston/`. Moving-piston entities live in
//! `crate::piston_moving`; the push line comes from `piston_resolver`.
//!
//! Entity pushing (`moveCollidedEntities`/`moveStuckEntities`) is the host's
//! [`LevelAccess::push_moving_piston_entities`] hook (`gameplay::piston_entities`).
//! Omitted: `Orientation`/`initialOrientation` and client-only paths.

use std::sync::LazyLock;

use super::connect::offset;
use super::piston_resolver::resolve;
use super::{dir, prop, set};
use crate::access::LevelAccess;
use crate::behavior;
use crate::game_event::{GameEvent, GameEventCtx};
use crate::neighbor;
use crate::piston_moving::{self, MovingPiston};
use crate::update::legacy_block_for;
use mc_data::block::{Block, BlockState, PushReaction};
use mc_data::math::BlockPos;

const PISTON: &str = "minecraft:piston";
const STICKY_PISTON: &str = "minecraft:sticky_piston";
const PISTON_HEAD: &str = "minecraft:piston_head";
const MOVING_PISTON: &str = "minecraft:moving_piston";

struct PistonLut {
    piston: Block,
    sticky: Block,
    head: Block,
    moving: Block,
    /// `[dir (0..6)][sticky (0..2)][short (0..2)]` -> `piston_head` state (24 entries).
    head_states: [[[BlockState; 2]; 2]; 6],
    /// `[dir (0..6)][sticky (0..2)]` -> `moving_piston` state (12 entries).
    moving_states: [[BlockState; 2]; 6],
    /// `[dir (0..6)][sticky (0..2)]` -> retracted `piston`/`sticky_piston` state (12 entries).
    retracted_bases: [[BlockState; 2]; 6],
}

static PISTON_LUT: LazyLock<PistonLut> = LazyLock::new(|| {
    let piston = Block::from_name(PISTON).expect("piston registered");
    let sticky = Block::from_name(STICKY_PISTON).expect("sticky_piston registered");
    let head = Block::from_name(PISTON_HEAD).expect("piston_head registered");
    let moving = Block::from_name(MOVING_PISTON).expect("moving_piston registered");
    let mut head_states = [[[BlockState::AIR; 2]; 2]; 6];
    let mut moving_states = [[BlockState::AIR; 2]; 6];
    let mut retracted_bases = [[BlockState::AIR; 2]; 6];
    for d in 0..6u8 {
        let dname = dir::name(d);
        for s in 0..2usize {
            let tname = if s == 1 { "sticky" } else { "normal" };
            let m = set(set(moving.default_state(), "facing", dname), "type", tname);
            moving_states[d as usize][s] = m;
            let b = set((if s == 1 { sticky } else { piston }).default_state(), "facing", dname);
            retracted_bases[d as usize][s] = b;
            for sh in 0..2usize {
                let h = set(
                    set(set(head.default_state(), "facing", dname), "type", tname),
                    "short",
                    if sh == 1 { "true" } else { "false" },
                );
                head_states[d as usize][s][sh] = h;
            }
        }
    }
    PistonLut { piston, sticky, head, moving, head_states, moving_states, retracted_bases }
});

#[inline(always)]
pub fn is_piston_base(state: BlockState) -> bool {
    let lut = &*PISTON_LUT;
    let b = state.block();
    b == lut.piston || b == lut.sticky
}

#[inline(always)]
pub(crate) fn is_sticky_base(state: BlockState) -> bool {
    state.block() == PISTON_LUT.sticky
}

#[inline(always)]
pub fn is_piston_head(state: BlockState) -> bool {
    state.block() == PISTON_LUT.head
}

#[inline(always)]
pub(crate) fn is_moving(state: BlockState) -> bool {
    state.block() == PISTON_LUT.moving
}

fn extended(state: BlockState) -> bool {
    prop(state, "extended") == Some("true")
}

pub(crate) fn facing(state: BlockState) -> u8 {
    prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH)
}

/// `PistonBaseBlock.isPushable` (`PistonBaseBlock`).
pub(crate) fn is_pushable(
    level: &impl LevelAccess,
    state: BlockState,
    pos: BlockPos,
    movement: u8,
    allow_destroy: bool,
    connection: u8,
) -> bool {
    // `pos.getY() < level.getMinY() || pos.getY() > level.getMaxY() || !level.getWorldBorder().isWithinBounds(pos)`
    // (`PistonBaseBlock`): a cell outside the world border is never pushable, so a push line stops at the wall.
    if pos.y < level.min_y() || pos.y >= level.max_y() || !level.is_within_world_border(pos) {
        return false;
    }
    if state.is_air() {
        return true;
    }
    if !level.is_within_world_border(offset(pos, movement)) {
        return false;
    }
    if movement == dir::DOWN && pos.y == level.min_y() {
        return false;
    }
    if movement == dir::UP && pos.y == level.max_y() - 1 {
        return false;
    }
    if !is_piston_base(state) {
        let physics = state.physics();
        if physics.destroy_speed == -1.0 {
            return false;
        }
        match physics.push_reaction {
            PushReaction::Immoveable => return false,
            PushReaction::Popped => return allow_destroy,
            PushReaction::Push => return movement == connection,
            _ => {}
        }
    } else if extended(state) {
        return false;
    }
    !state.physics().has_block_entity
}

/// `PistonBaseBlock.getNeighborSignal` (`PistonBaseBlock`): the five faces other than
/// the push face, the block itself from below, and the layer above it.
fn get_neighbor_signal(level: &impl LevelAccess, pos: BlockPos, facing: u8) -> bool {
    let has = |p: BlockPos, d: u8| super::redstone::signal(level, p, d) > 0;
    if dir::ALL.iter().any(|&d| d != facing && has(offset(pos, d), d)) {
        return true;
    }
    if has(pos, dir::DOWN) {
        return true;
    }
    let above = offset(pos, dir::UP);
    dir::ALL.iter().any(|&d| d != dir::DOWN && has(offset(above, d), d))
}

fn offset_n(pos: BlockPos, d: u8, n: usize) -> BlockPos {
    let mut p = pos;
    for _ in 0..n {
        p = offset(p, d);
    }
    p
}

/// `Level.removeBlock(pos, false)`: the fluid's legacy block, flag 3.
fn remove_block(server: &mut impl LevelAccess, pos: BlockPos) {
    let old = server.get_block(pos);
    server.set_block(pos, legacy_block_for(old), 3);
}

/// Iteration order of vanilla's `Maps.newHashMap()` holding the `deleteAfterMove`
/// keys (`PistonBaseBlock`): capacity 16, doubled while `n` exceeds 0.75 of
/// it, buckets walked in index order, insertion order kept within a bucket. Tree bins
/// (8+ collisions in one bucket) are not modelled.
fn hashmap_order(entries: &mut [(BlockPos, BlockState)], n: usize) {
    let mut cap: u32 = 16;
    while n as u32 > cap / 4 * 3 {
        cap <<= 1;
    }
    entries.sort_by_key(|(p, _)| {
        // `Vec3i.hashCode` = (y + z*31)*31 + x; `HashMap.hash` folds the high bits in.
        let h = (p.y.wrapping_add(p.z.wrapping_mul(31))).wrapping_mul(31).wrapping_add(p.x) as u32;
        (h ^ (h >> 16)) & (cap - 1)
    });
}

#[inline(always)]
fn moving_state(facing: u8, sticky: bool) -> BlockState {
    PISTON_LUT.moving_states[(facing as usize).min(5)][usize::from(sticky)]
}

#[inline(always)]
pub(crate) fn head_state(facing: u8, sticky: bool) -> BlockState {
    PISTON_LUT.head_states[(facing as usize).min(5)][usize::from(sticky)][0]
}

#[inline(always)]
pub(crate) fn head_state_with_short(facing: u8, sticky: bool, short: bool) -> BlockState {
    PISTON_LUT.head_states[(facing as usize).min(5)][usize::from(sticky)][usize::from(short)]
}

#[inline(always)]
fn retracted_base_state(facing: u8, sticky: bool) -> BlockState {
    PISTON_LUT.retracted_bases[(facing as usize).min(5)][usize::from(sticky)]
}

/// `PistonHeadBlock.isFittingBase` (`PistonHeadBlock`).
fn is_fitting_base(head: BlockState, base: BlockState) -> bool {
    let sticky = prop(head, "type") == Some("sticky");
    let base_name = if sticky { STICKY_PISTON } else { PISTON };
    base.block().name() == base_name && extended(base) && facing(base) == facing(head)
}

/// `PistonHeadBlock.canSurvive` (`PistonHeadBlock`).
fn head_can_survive(level: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let base = crate::access::ShapeContext::get_block(level, offset(pos, dir::opposite(facing(state))));
    is_fitting_base(state, base) || (is_moving(base) && facing(base) == facing(state))
}

/// `PistonHeadBlock.updateShape` (`PistonHeadBlock`): a head whose base vanishes breaks.
pub fn head_update_shape(
    level: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
) -> BlockState {
    if dir_to_neighbor == dir::opposite(facing(state)) && !head_can_survive(level, pos, state) {
        return BlockState::AIR;
    }
    state
}

/// `PistonHeadBlock.neighborChanged` (`PistonHeadBlock`): forwards the change to the
/// base when the head still has one.
pub fn head_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, changed: Block) {
    if head_can_survive(&*server, pos, state) {
        let base = offset(pos, dir::opposite(facing(state)));
        neighbor::neighbor_changed(server, base, pos, changed);
    }
}

/// `PistonHeadBlock.affectNeighborsAfterRemoval` (`PistonHeadBlock`): removing the head
/// breaks the extended base it was attached to.
pub fn head_affect_after_removal(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState) {
    let base = offset(pos, dir::opposite(facing(old)));
    let base_state = server.get_block(base);
    if is_fitting_base(old, base_state) {
        server.destroy_block(base, true, None);
    }
}

/// `PistonHeadBlock.playerWillDestroy` (`PistonHeadBlock`): a player who
/// prevents block drops (creative, not sneaking) breaking a head destroys its extended
/// base with no drops. Called before the head's own break.
pub fn head_player_will_destroy(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let base = offset(pos, dir::opposite(facing(state)));
    if is_fitting_base(state, server.get_block(base)) {
        server.destroy_block(base, false, None);
    }
}

/// `PistonBaseBlock.checkIfExtend` (`PistonBaseBlock`), run from neighbour changes and
/// placement.
pub fn check_if_extend(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let d = facing(state);
    let is_extended = extended(state);
    let extend = get_neighbor_signal(&*server, pos, d);
    if extend && !is_extended {
        if resolve(&*server, pos, d, true).is_some() {
            server.queue_block_event(pos, 0, d, state.block());
        }
    } else if !extend && is_extended {
        let pushed = offset_n(pos, d, 2);
        let pushed_state = server.get_block(pushed);
        let mut event = 1;
        // `PistonBaseBlock.checkIfExtend` (`PistonBaseBlock`).
        if is_moving(pushed_state) && facing(pushed_state) == d {
            if let Some(m) = server.world().moving_piston(pushed) {
                let handling = server.world().handling_tick;
                let now = server.world_ticks().game_time();
                if m.extending && (m.progress_o < 0.5 || m.last_ticked == now || handling) {
                    event = 2;
                }
            }
        }
        server.queue_block_event(pos, event, d, state.block());
    }
}

/// `PistonBaseBlock.triggerEvent` (`PistonBaseBlock`). Returns true when the event is
/// handled, which makes the caller broadcast it.
#[inline(never)]
fn trigger_event(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState, b0: u8, b1: u8) -> bool {
    let server = &mut server;
    let d = facing(state);
    let sticky = is_sticky_base(state);
    let extend = get_neighbor_signal(&*server, pos, d);
    if extend && (b0 == 1 || b0 == 2) {
        server.set_block(pos, set(state, "extended", "true"), 2);
        return false;
    }
    if !extend && b0 == 0 {
        return false;
    }
    if b0 == 0 {
        if !move_blocks(*server, pos, d, true) {
            return false;
        }
        let extended_state = set(state, "extended", "true");
        server.set_block(pos, extended_state, 67);
        let pitch = server.world_ticks_mut().random.next_float() * 0.25 + 0.6;
        server.broadcast_sound_at(pos, "minecraft:block.piston.extend", 0.5, pitch);
        server.game_event_at(GameEvent::BLOCK_ACTIVATE, pos, GameEventCtx::of_state(Some(extended_state)));
        return true;
    }
    if b0 != 1 && b0 != 2 {
        return true;
    }

    // Retract (b0 is 1 or 2).
    let arm = offset(pos, d);
    piston_moving::final_tick(server, arm);
    let moving = moving_state(d, sticky);
    server.set_block(pos, moving, 276);
    let moved = retracted_base_state((b1 & 7) % 6, sticky);
    server.world_mut().set_moving_piston(pos, MovingPiston::new(moved, d, false, true));
    behavior::update_neighbors_at(server, pos, moving.block());
    behavior::update_neighbour_shapes(server, pos, moving, 2, 512);

    if sticky {
        let two = offset_n(pos, d, 2);
        let two_state = server.get_block(two);
        let mut piston_piece = false;
        if is_moving(two_state) {
            if let Some(m) = server.world().moving_piston(two) {
                piston_piece = m.direction == d && m.extending;
            }
        }
        if piston_piece {
            piston_moving::final_tick(server, two);
        } else if b0 == 1
            && !two_state.is_air()
            && is_pushable(&*server, two_state, two, dir::opposite(d), false, d)
            && (matches!(two_state.physics().push_reaction, PushReaction::PushPull) || is_piston_base(two_state))
        {
            move_blocks(*server, pos, d, false);
        } else {
            remove_block(server, arm);
        }
    } else {
        remove_block(server, arm);
    }

    let pitch = server.world_ticks_mut().random.next_float() * 0.15 + 0.6;
    server.broadcast_sound_at(pos, "minecraft:block.piston.contract", 0.5, pitch);
    server.game_event_at(GameEvent::BLOCK_DEACTIVATE, pos, GameEventCtx::of_state(Some(moving)));
    true
}

/// `Level.doBlockEvent` for pistons: a block event whose cell no longer holds
/// the same piston is dropped. Returns true when the event was handled.
#[inline(always)]
pub fn do_block_event(server: &mut impl LevelAccess, pos: BlockPos, b0: u8, b1: u8, block: Block) -> bool {
    do_block_event_dyn(server, pos, b0, b1, block)
}

/// Non-generic core of [`do_block_event`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn do_block_event_dyn(server: &mut dyn LevelAccess, pos: BlockPos, b0: u8, b1: u8, block: Block) -> bool {
    let state = server.get_block(pos);
    if state.block() != block || !is_piston_base(state) {
        return false;
    }
    trigger_event(server, pos, state, b0, b1)
}

/// `PistonBaseBlock.moveBlocks` (`PistonBaseBlock`). Moves the structure resolved for
/// `piston_pos` along `d` and returns false when it cannot move.
#[inline(never)]
fn move_blocks(mut server: &mut dyn LevelAccess, piston_pos: BlockPos, d: u8, extending: bool) -> bool {
    let server = &mut server;
    let arm = offset(piston_pos, d);
    let removed_arm = if !extending && is_piston_head(server.get_block(arm)) {
        let prev = server.get_block(arm);
        server.set_block(arm, BlockState::AIR, 276);
        Some(prev)
    } else {
        None
    };
    let Some(res) = resolve(&*server, piston_pos, d, extending) else {
        return false;
    };
    let sticky = is_sticky_base(server.get_block(piston_pos));
    let push_dir = if extending { d } else { dir::opposite(d) };

    // Synchronous protection hook: allow plugins to veto piston moves crossing borders
    // before any block is mutated.
    let mut moved_to: Vec<BlockPos> = res.to_push.iter().map(|&p| offset(p, push_dir)).collect();
    if extending {
        moved_to.push(arm);
    }
    if !server.block_piston_allowed(
        piston_pos,
        d,
        extending,
        &res.to_push,
        &moved_to,
        &res.to_destroy,
    ) {
        if let Some(prev_arm) = removed_arm {
            server.set_block(arm, prev_arm, 276);
        }
        return false;
    }

    // Snapshot every pushed block before any cell is overwritten.
    let shapes: Vec<BlockState> = res.to_push.iter().map(|&p| server.get_block(p)).collect();
    // Cells to clear afterwards (vanilla uses a HashMap; this keeps insertion order).
    let mut delete_after_move: Vec<(BlockPos, BlockState)> =
        res.to_push.iter().zip(shapes.iter()).map(|(&p, &s)| (p, s)).collect();
    let mut to_update: Vec<BlockState> = Vec::with_capacity(res.to_push.len() + res.to_destroy.len());

    for &pos in res.to_destroy.iter().rev() {
        let state = server.get_block(pos);
        crate::update::drop_block_resources(server, pos, state, None);
        server.set_block(pos, BlockState::AIR, 18);
        server.game_event_at(GameEvent::BLOCK_DESTROY, pos, GameEventCtx::of_state(Some(state)));
        to_update.push(state);
    }

    for i in (0..res.to_push.len()).rev() {
        let p = res.to_push[i];
        let target = offset(p, push_dir);
        delete_after_move.retain(|(q, _)| *q != target);
        server.set_block(target, moving_state(d, false), 324);
        server.world_mut().set_moving_piston(target, MovingPiston::new(shapes[i], d, extending, false));
        to_update.push(shapes[i]);
    }

    if extending {
        server.set_block(arm, moving_state(d, sticky), 324);
        server.world_mut().set_moving_piston(arm, MovingPiston::new(head_state(d, sticky), d, true, true));
        delete_after_move.retain(|(q, _)| *q != arm);
    }

    hashmap_order(&mut delete_after_move, res.to_push.len());

    for &(p, _) in &delete_after_move {
        server.set_block(p, BlockState::AIR, 82);
    }
    for &(p, old) in &delete_after_move {
        behavior::update_indirect_neighbour_shapes(server, p, old, 2);
        behavior::update_neighbour_shapes(server, p, BlockState::AIR, 2, 512);
        behavior::update_indirect_neighbour_shapes(server, p, BlockState::AIR, 2);
    }

    // Pass 1: destroyed blocks, then the pushed blocks in the same reverse order.
    let mut idx = 0;
    for &pos in res.to_destroy.iter().rev() {
        let state = to_update[idx];
        idx += 1;
        behavior::affect_neighbors_after_removal(server, pos, state, false);
        behavior::update_indirect_neighbour_shapes(server, pos, state, 2);
        behavior::update_neighbors_at(server, pos, state.block());
    }
    // Pass 2: neighbour updates for the pushed blocks.
    for i in (0..res.to_push.len()).rev() {
        let state = to_update[idx];
        idx += 1;
        behavior::update_neighbors_at(server, res.to_push[i], state.block());
    }
    if extending {
        behavior::update_neighbors_at(server, arm, PISTON_LUT.head);
    }
    true
}

/// `MovingPistonBlock.destroy` (`MovingPistonBlock`): breaking a moving piston also
/// removes the extended base behind it.
pub fn moving_piston_destroy(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let rel = offset(pos, dir::opposite(facing(state)));
    let base = server.get_block(rel);
    if is_piston_base(base) && extended(base) {
        remove_block(server, rel);
    }
}

/// `MovingPistonBlock.useWithoutItem` (`MovingPistonBlock`): a moving-piston cell with no
/// entity behind it is stale and gets cleared. Returns true when consumed.
pub fn moving_piston_use(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    if server.world().moving_piston(pos).is_none() {
        remove_block(server, pos);
        return true;
    }
    false
}
