//! `SideChainPartBlock` (`SideChainPartBlock`,
//! 26.2) and its `side_chain` property `SideChainPart`
//! (`SideChainPart`).
//!
//! A powered wooden shelf joins its powered neighbours of the same facing into
//! one chain (at most `getMaxChainLength()` shelves long). Each member's
//! `side_chain` property records which of its sides is joined. The Java
//! interface's default methods are this module's trait default methods; an
//! implementor (`shelf::ShelfBlock`) supplies the state accessors.
//!
//! Neighbour reads go through [`LevelAccess::get_block`] and the flag-3 writes
//! through [`LevelAccess::set_block`], so each write runs the host's full
//! `setBlock` pipeline (the touched shelf's own `onPlace`/`onRemove` included),
//! as vanilla's `level.setBlock(pos, state, 3)` does.

use rustc_hash::FxHashMap;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::LevelAccess;
use crate::blocks::dir;

/// `SideChainPart` (`SideChainPart`), the `side_chain` property values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideChainPart {
    Unconnected,
    Right,
    Center,
    Left,
}

impl SideChainPart {
    /// `getSerializedName` (`SideChainPart`).
    pub fn name(self) -> &'static str {
        match self {
            SideChainPart::Unconnected => "unconnected",
            SideChainPart::Right => "right",
            SideChainPart::Center => "center",
            SideChainPart::Left => "left",
        }
    }

    /// The property value for a serialized name, `None` for any other string.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "unconnected" => Some(SideChainPart::Unconnected),
            "right" => Some(SideChainPart::Right),
            "center" => Some(SideChainPart::Center),
            "left" => Some(SideChainPart::Left),
            _ => None,
        }
    }

    /// `isConnected` (`SideChainPart`).
    pub fn is_connected(self) -> bool {
        self != SideChainPart::Unconnected
    }

    /// `isConnectionTowards` (`SideChainPart`).
    pub fn is_connection_towards(self, end_part: SideChainPart) -> bool {
        self == SideChainPart::Center || self == end_part
    }

    /// `isChainEnd` (`SideChainPart`).
    pub fn is_chain_end(self) -> bool {
        self != SideChainPart::Center
    }

    /// `whenConnectedToTheRight` (`SideChainPart`).
    pub fn when_connected_to_the_right(self) -> Self {
        match self {
            SideChainPart::Unconnected | SideChainPart::Left => SideChainPart::Left,
            SideChainPart::Right | SideChainPart::Center => SideChainPart::Center,
        }
    }

    /// `whenConnectedToTheLeft` (`SideChainPart`).
    pub fn when_connected_to_the_left(self) -> Self {
        match self {
            SideChainPart::Unconnected | SideChainPart::Right => SideChainPart::Right,
            SideChainPart::Center | SideChainPart::Left => SideChainPart::Center,
        }
    }

    /// `whenDisconnectedFromTheRight` (`SideChainPart`).
    pub fn when_disconnected_from_the_right(self) -> Self {
        match self {
            SideChainPart::Unconnected | SideChainPart::Left => SideChainPart::Unconnected,
            SideChainPart::Right | SideChainPart::Center => SideChainPart::Right,
        }
    }

    /// `whenDisconnectedFromTheLeft` (`SideChainPart`).
    pub fn when_disconnected_from_the_left(self) -> Self {
        match self {
            SideChainPart::Unconnected | SideChainPart::Right => SideChainPart::Unconnected,
            SideChainPart::Center | SideChainPart::Left => SideChainPart::Left,
        }
    }
}

/// `SideChainPartBlock` (`SideChainPartBlock`). The implementor
/// supplies the five accessors; the chain algorithm is the default methods.
pub trait SideChainPartBlock {
    /// `getSideChainPart(state)`.
    fn side_chain_part(&self, state: BlockState) -> SideChainPart;

    /// `setSideChainPart(state, newPart)`.
    fn set_side_chain_part(&self, state: BlockState, part: SideChainPart) -> BlockState;

    /// `getFacing(state)`, as a [`dir`] id.
    fn facing_of(&self, state: BlockState) -> u8;

    /// `isConnectable(state)`.
    fn is_connectable(&self, state: BlockState) -> bool;

    /// `getMaxChainLength()`.
    fn max_chain_length(&self) -> i32;

    /// `getAllBlocksConnectedTo` (`SideChainPartBlock`): the chain
    /// through `pos`, ordered from the far left to the far right. Empty when
    /// `pos` is not connectable.
    fn all_blocks_connected_to<L: LevelAccess>(&self, level: &L, pos: BlockPos) -> Vec<BlockPos> {
        let state = level.get_block(pos);
        if !self.is_connectable(state) {
            return Vec::new();
        }
        let mut neighbors = Neighbors::new(pos, self.facing_of(state));
        let lefts = collect_connecting_towards(self, level, &mut neighbors, Side::Left, SideChainPart::Left);
        let rights = collect_connecting_towards(self, level, &mut neighbors, Side::Right, SideChainPart::Right);
        // `results::addFirst` for the left side reverses the discovery
        // order; `results::addLast` for the right side keeps it.
        let mut results: Vec<BlockPos> = lefts.into_iter().rev().collect();
        results.push(pos);
        results.extend(rights);
        results
    }

    /// `updateNeighborsAfterPoweringDown` (`SideChainPartBlock`): the
    /// powered-down shelf cuts its two adjacent links.
    fn update_neighbors_after_powering_down<L: LevelAccess>(&self, level: &mut L, pos: BlockPos, state: BlockState) {
        let mut neighbors = Neighbors::new(pos, self.facing_of(state));
        let left = neighbors.get(self, level, Side::Left, 1);
        disconnect_from_right(self, level, left);
        let right = neighbors.get(self, level, Side::Right, 1);
        disconnect_from_left(self, level, right);
    }

    /// `updateSelfAndNeighborsOnPoweringUp` (`SideChainPartBlock`):
    /// a freshly powered shelf joins the chains on either side it can reach
    /// within the maximum length, and each joined neighbour is rewritten.
    fn update_self_and_neighbors_on_powering_up<L: LevelAccess>(
        &self,
        level: &mut L,
        pos: BlockPos,
        state: BlockState,
        old_state: BlockState,
    ) {
        if !self.is_connectable(state) || is_being_updated_by_neighbor(self, state, old_state) {
            return;
        }
        let mut neighbors = Neighbors::new(pos, self.facing_of(state));
        let mut new_part_for_self = SideChainPart::Unconnected;
        let left = neighbors.get(self, level, Side::Left, 1);
        let existing_chain_on_the_left = if left.is_connectable() {
            self.all_blocks_connected_to(level, left.pos()).len() as i32
        } else {
            0
        };
        let right = neighbors.get(self, level, Side::Right, 1);
        let existing_chain_on_the_right = if right.is_connectable() {
            self.all_blocks_connected_to(level, right.pos()).len() as i32
        } else {
            0
        };
        let mut current_chain_length = 1;
        if can_connect(self, existing_chain_on_the_left, current_chain_length) {
            new_part_for_self = new_part_for_self.when_connected_to_the_left();
            connect_to_the_right(self, level, left);
            current_chain_length += existing_chain_on_the_left;
        }
        if can_connect(self, existing_chain_on_the_right, current_chain_length) {
            new_part_for_self = new_part_for_self.when_connected_to_the_right();
            connect_to_the_left(self, level, right);
        }
        set_part(self, level, pos, new_part_for_self);
    }
}

/// `canConnect` (`SideChainPartBlock`).
fn can_connect<B: SideChainPartBlock + ?Sized>(block: &B, new_blocks_to_connect_to: i32, current_chain_length: i32) -> bool {
    new_blocks_to_connect_to > 0 && current_chain_length + new_blocks_to_connect_to <= block.max_chain_length()
}

/// `isBeingUpdatedByNeighbor` (`SideChainPartBlock`).
fn is_being_updated_by_neighbor<B: SideChainPartBlock + ?Sized>(block: &B, state: BlockState, old_state: BlockState) -> bool {
    let is_getting_connected = block.side_chain_part(state).is_connected();
    let has_been_connected_before = block.is_connectable(old_state) && block.side_chain_part(old_state).is_connected();
    is_getting_connected || has_been_connected_before
}

/// `setPart` (`SideChainPartBlock`): the write is skipped when the
/// part already matches, and runs flag 3 otherwise.
fn set_part<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &mut L, pos: BlockPos, new_part: SideChainPart) {
    let state = level.get_block(pos);
    if block.side_chain_part(state) != new_part {
        level.set_block(pos, block.set_side_chain_part(state, new_part), 3);
    }
}

fn connect_to_the_right<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &mut L, neighbor: Neighbor) {
    if let Neighbor::Chain { pos, part } = neighbor {
        set_part(block, level, pos, part.when_connected_to_the_right());
    }
}

fn connect_to_the_left<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &mut L, neighbor: Neighbor) {
    if let Neighbor::Chain { pos, part } = neighbor {
        set_part(block, level, pos, part.when_connected_to_the_left());
    }
}

fn disconnect_from_right<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &mut L, neighbor: Neighbor) {
    if let Neighbor::Chain { pos, part } = neighbor {
        set_part(block, level, pos, part.when_disconnected_from_the_right());
    }
}

fn disconnect_from_left<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &mut L, neighbor: Neighbor) {
    if let Neighbor::Chain { pos, part } = neighbor {
        set_part(block, level, pos, part.when_disconnected_from_the_left());
    }
}

/// `SideChainPartBlock.Neighbor`, sealed over `EmptyNeighbor` and
/// `SideChainNeighbor` (`SideChainPartBlock`). A chain neighbour
/// carries the part it had when it was read, as the Java record does.
#[derive(Clone, Copy, Debug)]
enum Neighbor {
    Empty(BlockPos),
    Chain { pos: BlockPos, part: SideChainPart },
}

impl Neighbor {
    fn pos(self) -> BlockPos {
        match self {
            Neighbor::Empty(pos) | Neighbor::Chain { pos, .. } => pos,
        }
    }

    /// `isConnectable` (`EmptyNeighbor` false, `SideChainNeighbor` true).
    fn is_connectable(self) -> bool {
        matches!(self, Neighbor::Chain { .. })
    }

    /// `isUnconnectableOrChainEnd` (`EmptyNeighbor` true, `SideChainNeighbor`
    /// `part.isChainEnd()`).
    fn is_unconnectable_or_chain_end(self) -> bool {
        match self {
            Neighbor::Empty(_) => true,
            Neighbor::Chain { part, .. } => part.is_chain_end(),
        }
    }

    /// `connectsTowards` (`EmptyNeighbor` false, `SideChainNeighbor`
    /// `part.isConnectionTowards(endPart)`).
    fn connects_towards(self, end_part: SideChainPart) -> bool {
        match self {
            Neighbor::Empty(_) => false,
            Neighbor::Chain { part, .. } => part.is_connection_towards(end_part),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Side {
    Left,
    Right,
}

/// `SideChainPartBlock.Neighbors`: the neighbours of `center`
/// along its facing's clockwise (left) and counter-clockwise (right) axis,
/// read once and cached by absolute position.
struct Neighbors {
    center: BlockPos,
    facing: u8,
    cache: FxHashMap<BlockPos, Neighbor>,
}

impl Neighbors {
    fn new(center: BlockPos, facing: u8) -> Self {
        Self { center, facing, cache: FxHashMap::default() }
    }

    /// `getOrCreateNeighbor(dir, steps)` over `left`/`right`
    /// : `Direction.getClockWise` for the left side and
    /// `getCounterClockWise` for the right.
    fn get<B: SideChainPartBlock + ?Sized, L: LevelAccess>(&mut self, block: &B, level: &L, side: Side, steps: i32) -> Neighbor {
        let direction = match side {
            Side::Left => dir::clockwise(self.facing),
            Side::Right => dir::counter_clockwise(self.facing),
        };
        let (dx, dy, dz) = dir::step(direction);
        let pos = BlockPos::new(self.center.x + dx * steps, self.center.y + dy * steps, self.center.z + dz * steps);
        let facing = self.facing;
        *self.cache.entry(pos).or_insert_with(|| create_neighbor(block, level, pos, facing))
    }
}

/// `createNewNeighbor`: a neighbour is a chain member only when it
/// is connectable and faces the same way as the centre.
fn create_neighbor<B: SideChainPartBlock + ?Sized, L: LevelAccess>(block: &B, level: &L, pos: BlockPos, facing: u8) -> Neighbor {
    let state = level.get_block(pos);
    if block.is_connectable(state) && block.facing_of(state) == facing {
        Neighbor::Chain { pos, part: block.side_chain_part(state) }
    } else {
        Neighbor::Empty(pos)
    }
}

/// `addBlocksConnectingTowards`, collecting in discovery order: the
/// steps run `1..maxChainLength`, a neighbour facing `end_part` is kept, and
/// the walk stops at an unconnectable cell or a chain end.
fn collect_connecting_towards<B: SideChainPartBlock + ?Sized, L: LevelAccess>(
    block: &B,
    level: &L,
    neighbors: &mut Neighbors,
    side: Side,
    end_part: SideChainPart,
) -> Vec<BlockPos> {
    let mut found = Vec::new();
    for steps in 1..block.max_chain_length() {
        let neighbor = neighbors.get(block, level, side, steps);
        if neighbor.connects_towards(end_part) {
            found.push(neighbor.pos());
        }
        if neighbor.is_unconnectable_or_chain_end() {
            break;
        }
    }
    found
}
