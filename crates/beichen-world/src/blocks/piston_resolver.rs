//! `PistonStructureResolver` (26.3): which blocks a piston pushes or
//! breaks, including slime/honey branching. Read-only; `piston::move_blocks`
//! applies the result. Vanilla path: `world/level/block/piston/`.

use std::sync::LazyLock;

use super::connect::offset;
use super::dir;
use super::piston::is_pushable;
use crate::access::LevelAccess;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `PistonStructureResolver.MAX_PUSH_DEPTH` (12): cap on the push list.
const MAX_PUSH: usize = 12;

static STICKY_BLOCKS: LazyLock<(Option<Block>, Option<Block>)> = LazyLock::new(|| {
    (
        Block::from_name("minecraft:slime_block"),
        Block::from_name("minecraft:honey_block"),
    )
});

/// Result of [`resolve`]. `to_destroy` holds `PushReaction.DESTROY` blocks
/// (`Popped` in Beichen) that break instead of moving.
pub(crate) struct Resolved {
    pub to_push: Vec<BlockPos>,
    pub to_destroy: Vec<BlockPos>,
}

/// `PistonStructureResolver.isSticky` (`PistonStructureResolver`): slime and honey blocks.
#[inline(always)]
pub(crate) fn is_sticky(state: BlockState) -> bool {
    let (slime, honey) = *STICKY_BLOCKS;
    let b = Some(state.block());
    b == slime || b == honey
}

/// `PistonStructureResolver.canStickToEachOther` (`PistonStructureResolver`): honey never sticks to
/// slime, otherwise either side being sticky joins the two.
#[inline(always)]
fn can_stick(a: BlockState, b: BlockState) -> bool {
    let (slime, honey) = *STICKY_BLOCKS;
    let (ab, bb) = (Some(a.block()), Some(b.block()));
    if (ab == honey && bb == slime) || (ab == slime && bb == honey) {
        return false;
    }
    (ab == slime || ab == honey) || (bb == slime || bb == honey)
}

fn offset_n(pos: BlockPos, d: u8, n: usize) -> BlockPos {
    let mut p = pos;
    for _ in 0..n {
        p = offset(p, d);
    }
    p
}

/// `PistonStructureResolver.resolve` (`PistonStructureResolver`). Resolves the push line for one
/// piston event. Extend pushes from
/// `piston + dir`; retract pulls from `piston + 2*dir` in the opposite
/// direction. Returns `None` when the structure cannot move.
pub(crate) fn resolve(
    level: &impl LevelAccess,
    piston_pos: BlockPos,
    piston_dir: u8,
    extending: bool,
) -> Option<Resolved> {
    let push_dir = if extending { piston_dir } else { dir::opposite(piston_dir) };
    let start = offset_n(piston_pos, piston_dir, if extending { 1 } else { 2 });
    let mut r = Resolver {
        level,
        piston_pos,
        piston_dir,
        push_dir,
        to_push: Vec::new(),
        to_destroy: Vec::new(),
    };
    if !r.run(start, extending) {
        return None;
    }
    Some(Resolved { to_push: r.to_push, to_destroy: r.to_destroy })
}

struct Resolver<'a, L: LevelAccess> {
    level: &'a L,
    piston_pos: BlockPos,
    piston_dir: u8,
    push_dir: u8,
    to_push: Vec<BlockPos>,
    to_destroy: Vec<BlockPos>,
}

impl<L: LevelAccess> Resolver<'_, L> {
    /// `PistonStructureResolver.resolve`.
    fn run(&mut self, start: BlockPos, extending: bool) -> bool {
        let next = self.level.get_block(start);
        if !is_pushable(self.level, next, start, self.push_dir, false, self.piston_dir) {
            if extending && matches!(next.physics().push_reaction, mc_data::block::PushReaction::Popped) {
                self.to_destroy.push(start);
                return true;
            }
            return false;
        }
        if !self.add_block_line(start, self.push_dir) {
            return false;
        }
        let mut i = 0;
        while i < self.to_push.len() {
            let pos = self.to_push[i];
            if is_sticky(self.level.get_block(pos)) && !self.add_branching_blocks(pos) {
                return false;
            }
            i += 1;
        }
        true
    }

    /// `PistonStructureResolver.addBlockLine`.
    fn add_block_line(&mut self, start: BlockPos, direction: u8) -> bool {
        let mut next = self.level.get_block(start);
        if next.is_air() {
            return true;
        }
        if !is_pushable(self.level, next, start, self.push_dir, false, direction) {
            return true;
        }
        if start == self.piston_pos || self.to_push.contains(&start) {
            return true;
        }
        let back = dir::opposite(self.push_dir);
        let mut count = 1usize;
        if count + self.to_push.len() > MAX_PUSH {
            return false;
        }
        while is_sticky(next) {
            let pos = offset_n(start, back, count);
            let prev = next;
            next = self.level.get_block(pos);
            if next.is_air()
                || !can_stick(prev, next)
                || !is_pushable(self.level, next, pos, self.push_dir, false, back)
                || pos == self.piston_pos
            {
                break;
            }
            count += 1;
            if count + self.to_push.len() > MAX_PUSH {
                return false;
            }
        }
        let mut blocks_added = 0usize;
        for i in (0..count).rev() {
            self.to_push.push(offset_n(start, back, i));
            blocks_added += 1;
        }
        let mut i = 1usize;
        loop {
            let pos = offset_n(start, self.push_dir, i);
            if let Some(collision) = self.to_push.iter().position(|&p| p == pos) {
                self.reorder_list_at_collision(blocks_added, collision);
                let last = (collision + blocks_added).min(self.to_push.len() - 1);
                for j in 0..=last {
                    let p = self.to_push[j];
                    if is_sticky(self.level.get_block(p)) && !self.add_branching_blocks(p) {
                        return false;
                    }
                }
                return true;
            }
            let next = self.level.get_block(pos);
            if next.is_air() {
                return true;
            }
            if !is_pushable(self.level, next, pos, self.push_dir, true, self.push_dir) || pos == self.piston_pos {
                return false;
            }
            if matches!(next.physics().push_reaction, mc_data::block::PushReaction::Popped) {
                self.to_destroy.push(pos);
                return true;
            }
            if self.to_push.len() >= MAX_PUSH {
                return false;
            }
            self.to_push.push(pos);
            blocks_added += 1;
            i += 1;
        }
    }

    /// `PistonStructureResolver.reorderListAtCollision`: the new line joins
    /// the list where it collided with an existing entry (in-place, zero heap allocs).
    fn reorder_list_at_collision(&mut self, blocks_added: usize, collision: usize) {
        self.to_push[collision..].rotate_right(blocks_added);
    }

    /// `PistonStructureResolver.addBranchingBlocks`: sticky neighbours
    /// perpendicular to the push axis join the structure.
    fn add_branching_blocks(&mut self, from: BlockPos) -> bool {
        let from_state = self.level.get_block(from);
        for &d in dir::ALL.iter() {
            if (d >> 1) == (self.push_dir >> 1) {
                continue;
            }
            let neighbour = offset(from, d);
            let neighbour_state = self.level.get_block(neighbour);
            if can_stick(neighbour_state, from_state) && !self.add_block_line(neighbour, d) {
                return false;
            }
        }
        true
    }
}
