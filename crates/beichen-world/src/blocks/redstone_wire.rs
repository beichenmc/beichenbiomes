//! `RedstoneWireBlock` (26.3): connection state, shape updates, placement and
//! signal getters. Ports `block/RedstoneWireBlock`. The power evaluator and
//! neighbour hooks live in `redstone_wire_power.rs`.
//!
//! The vanilla `shouldSignal` field is passed as a `should_signal` argument instead
//! of living on the block instance. The experimental evaluator (`REDSTONE_EXPERIMENTS`)
//! is not ported.

use std::sync::LazyLock;

use super::connect::offset;
use super::redstone::{self, rkind};
use super::{dir, set, sturdy};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `Blocks.REDSTONE_WIRE` registry name.
pub const NAME: &str = "minecraft:redstone_wire";

/// `RedstoneSide` (RedstoneWireBlock): one horizontal connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    /// `NONE`.
    Off,
    /// `SIDE`.
    Side,
    /// `UP`.
    Up,
}

impl Side {
    pub(super) fn connected(self) -> bool {
        self != Side::Off
    }

    fn value(self) -> &'static str {
        match self {
            Side::Off => "none",
            Side::Side => "side",
            Side::Up => "up",
        }
    }
}

/// One side per direction constant; only N/E/S/W are used.
pub(super) type Sides = [Side; 6];

/// `Direction.Plane.HORIZONTAL` order.
pub(super) const HORIZONTAL: [u8; 4] = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST];

/// Precomputed `[shape_idx (0..81)][power (0..16)]` -> `BlockState` LUT for
/// `minecraft:redstone_wire` (2.5 KiB total). Replaces 4× `with_property`
/// string lookups in `with_sides` and `wire_with_power` with 1 array load.
static WIRE_STATE_LUT: LazyLock<Box<[[BlockState; 16]; 81]>> = LazyLock::new(|| {
    let mut lut = Box::new([[BlockState::AIR; 16]; 81]);
    let Some(block) = redstone::wire_block() else {
        return lut;
    };
    let default = block.default_state();
    for id in 0..BlockState::count() {
        let st = BlockState(id as u16);
        if st.block() != block {
            continue;
        }
        let m = redstone::meta(st);
        let p = (m.own() as usize).min(15);
        let idx = shape_index_from_packed(m.aux);
        lut[idx][p] = st;
    }
    // Sanity fallback if any slot remained AIR.
    for row in lut.iter_mut() {
        for cell in row.iter_mut() {
            if *cell == BlockState::AIR {
                *cell = default;
            }
        }
    }
    lut
});

#[inline(always)]
fn side_from_bits(bits: u8) -> Side {
    match bits & 3 {
        1 => Side::Side,
        2 => Side::Up,
        _ => Side::Off,
    }
}

#[inline(always)]
fn side_to_idx(s: Side) -> usize {
    match s {
        Side::Off => 0,
        Side::Side => 1,
        Side::Up => 2,
    }
}

#[inline(always)]
fn shape_index_from_packed(packed: u8) -> usize {
    let n = (packed & 3) as usize;
    let e = ((packed >> 2) & 3) as usize;
    let s = ((packed >> 4) & 3) as usize;
    let w = ((packed >> 6) & 3) as usize;
    ((n * 3 + e) * 3 + s) * 3 + w
}

/// `state.is(REDSTONE_WIRE)`.
#[inline(always)]
pub fn is_wire(state: BlockState) -> bool {
    redstone::wire_block() == Some(state.block())
}

/// `POWER` property (0..=15) via O(1) `RedstoneMeta` LUT.
#[inline(always)]
pub(super) fn power(state: BlockState) -> i32 {
    redstone::meta(state).own()
}

/// Fast `set(state, "power", target)` via 2.5 KiB `WIRE_STATE_LUT`.
#[inline(always)]
pub(super) fn wire_with_power_fast(state: BlockState, target: usize) -> BlockState {
    let m = redstone::meta(state);
    if m.is_wire() {
        WIRE_STATE_LUT[shape_index_from_packed(m.aux)][target & 15]
    } else {
        set(state, "power", &target.to_string())
    }
}

/// The four horizontal `NONE`/`SIDE`/`UP` properties via O(1) `RedstoneMeta` LUT.
#[inline(always)]
pub(super) fn sides_of(state: BlockState) -> Sides {
    let m = redstone::meta(state);
    if !m.is_wire() {
        return [Side::Off; 6];
    }
    let packed = m.aux;
    let mut sides = [Side::Off; 6];
    sides[dir::NORTH as usize] = side_from_bits(packed);
    sides[dir::EAST as usize] = side_from_bits(packed >> 2);
    sides[dir::SOUTH as usize] = side_from_bits(packed >> 4);
    sides[dir::WEST as usize] = side_from_bits(packed >> 6);
    sides
}

/// Rewrites the four horizontal properties; `power` and the rest are kept.
#[inline]
fn with_sides(state: BlockState, sides: &Sides) -> BlockState {
    let m = redstone::meta(state);
    if m.is_wire() {
        let idx = ((side_to_idx(sides[dir::NORTH as usize]) * 3
            + side_to_idx(sides[dir::EAST as usize]))
            * 3
            + side_to_idx(sides[dir::SOUTH as usize]))
            * 3
            + side_to_idx(sides[dir::WEST as usize]);
        return WIRE_STATE_LUT[idx][(m.own() as usize) & 15];
    }
    HORIZONTAL
        .iter()
        .fold(state, |s, &d| set(s, dir::name(d), sides[d as usize].value()))
}

/// `RedstoneWireBlock.isDot` (`RedstoneWireBlock`): no
/// horizontal side connected.
#[inline]
fn is_dot(sides: &Sides) -> bool {
    HORIZONTAL.iter().all(|&d| !sides[d as usize].connected())
}

/// `RedstoneWireBlock.isCross` (`RedstoneWireBlock`):
/// all four horizontal sides connected.
#[inline]
fn is_cross(sides: &Sides) -> bool {
    HORIZONTAL.iter().all(|&d| sides[d as usize].connected())
}

#[inline(always)]
fn is_trapdoor(state: BlockState) -> bool {
    redstone::meta(state).is_trapdoor()
}

/// `RedstoneWireBlock.canSurviveOn` (`RedstoneWireBlock`):
/// a sturdy top face, or a hopper.
#[inline]
fn can_survive_on(world: &impl ShapeContext, pos: BlockPos) -> bool {
    sturdy(world, pos, dir::UP) || redstone::meta(world.get_block(pos)).is_hopper()
}

/// `RedstoneWireBlock.canSurvive` (RedstoneWireBlock).
pub fn can_survive(world: &impl ShapeContext, pos: BlockPos) -> bool {
    can_survive_on(world, offset(pos, dir::DOWN))
}

/// `RedstoneWireBlock.shouldConnectTo` (`RedstoneWireBlock`):
/// `state.shouldRedstoneWireConnectTo(level, pos, direction)`, where the two-argument form passes a null
/// `direction` (`probe` is `None`). The per-block overrides are the arms below, each cited on its own line.
/// `RedstoneWireBlock.shouldRedstoneWireConnectTo` (`RedstoneWireBlock`): always true.
/// `RepeaterBlock.shouldRedstoneWireConnectTo` (`RepeaterBlock`): the repeater's own axis; a null direction never matches.
/// `ObserverBlock.shouldRedstoneWireConnectTo` (`ObserverBlock`): only the observer's FACING side.
/// `BlockBehaviour.shouldRedstoneWireConnectTo` (`BlockBehaviour`): `isSignalSource() && direction != null`.
#[inline]
fn should_connect_to(state: BlockState, probe: Option<u8>) -> bool {
    let m = redstone::meta(state);
    match m.kind {
        rkind::REDSTONE_WIRE => true,
        rkind::REPEATER => {
            probe.is_some_and(|d| m.dir() == Some(d) || m.dir() == Some(dir::opposite(d)))
        }
        rkind::OBSERVER => probe.is_some() && m.dir() == probe,
        _ => probe.is_some() && m.is_signal_source(),
    }
}

/// `Block.isSignalSource` overrides (26.3), via O(1) `RedstoneMeta` LUT.
#[inline(always)]
pub fn is_signal_source(state: BlockState) -> bool {
    redstone::meta(state).is_signal_source()
}

/// `RedstoneWireBlock.getConnectingSide(level, pos, d, canConnectUp)`
/// (RedstoneWireBlock).
fn connecting_side(world: &impl ShapeContext, pos: BlockPos, d: u8, can_connect_up: bool) -> Side {
    let rel = offset(pos, d);
    let rel_state = world.get_block(rel);
    if can_connect_up {
        let placeable = is_trapdoor(rel_state) || can_survive_on(world, rel);
        if placeable && should_connect_to(world.get_block(offset(rel, dir::UP)), None) {
            return if sturdy(world, rel, dir::opposite(d)) { Side::Up } else { Side::Side };
        }
    }
    let blocked = !should_connect_to(rel_state, Some(d))
        && (rel_state.physics().is_redstone_conductor
            || !should_connect_to(world.get_block(offset(rel, dir::DOWN)), None));
    if blocked { Side::Off } else { Side::Side }
}

/// `RedstoneWireBlock.getConnectingSide(level, pos, d)` (RedstoneWireBlock).
fn connecting_side_at(world: &impl ShapeContext, pos: BlockPos, d: u8) -> Side {
    let can_connect_up = !world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    connecting_side(world, pos, d, can_connect_up)
}

/// `RedstoneWireBlock.getMissingConnections` (RedstoneWireBlock), from an
/// all-NONE base, so all four sides are computed.
fn missing_connections(world: &impl ShapeContext, pos: BlockPos) -> Sides {
    let can_connect_up = !world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    let mut sides = [Side::Off; 6];
    for d in HORIZONTAL {
        sides[d as usize] = connecting_side(world, pos, d, can_connect_up);
    }
    sides
}

/// `RedstoneWireBlock.getConnectionState` (RedstoneWireBlock). Keeps `power`.
pub fn connection_state(world: &impl ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    let was_dot = is_dot(&sides_of(state));
    let mut sides = missing_connections(world, pos);
    if was_dot && is_dot(&sides) {
        return with_sides(state, &sides);
    }
    let (n, e, s, w) = (dir::NORTH as usize, dir::EAST as usize, dir::SOUTH as usize, dir::WEST as usize);
    let ns_empty = !sides[n].connected() && !sides[s].connected();
    let ew_empty = !sides[e].connected() && !sides[w].connected();
    if !sides[w].connected() && ns_empty {
        sides[w] = Side::Side;
    }
    if !sides[e].connected() && ns_empty {
        sides[e] = Side::Side;
    }
    if !sides[n].connected() && ew_empty {
        sides[n] = Side::Side;
    }
    if !sides[s].connected() && ew_empty {
        sides[s] = Side::Side;
    }
    with_sides(state, &sides)
}

/// `RedstoneWireBlock.updateShape` (RedstoneWireBlock).
pub fn update_shape(
    world: &impl ShapeContext,
    state: BlockState,
    pos: BlockPos,
    d: u8,
    _neighbor_state: BlockState,
) -> BlockState {
    if d == dir::DOWN {
        return if can_survive_on(world, offset(pos, dir::DOWN)) { state } else { BlockState::AIR };
    }
    if d == dir::UP {
        return connection_state(world, state, pos);
    }
    let side = connecting_side_at(world, pos, d);
    let sides = sides_of(state);
    if side.connected() == sides[d as usize].connected() && !is_cross(&sides) {
        let mut next = sides;
        next[d as usize] = side;
        return with_sides(state, &next);
    }
    // `crossState.setValue(POWER, state.POWER).setValue(d, sc)`: all four SIDE, then `d`.
    let mut cross = [Side::Side; 6];
    cross[d as usize] = side;
    connection_state(world, with_sides(state, &cross), pos)
}

/// `RedstoneWireBlock.getStateForPlacement`: the all-SIDE cross with `power` 0 (the
/// default state), then `getConnectionState`.
pub fn state_for_placement(world: &impl ShapeContext, pos: BlockPos, default: BlockState) -> BlockState {
    connection_state(world, with_sides(default, &[Side::Side; 6]), pos)
}

/// `RedstoneWireBlock.useWithoutItem` (`RedstoneWireBlock`), past the
/// `mayBuild` gate the caller checks: a cross becomes the default dot, a dot becomes the all-SIDE cross, `power` is
/// kept, and `getConnectionState` rebuilds the sides. A changed state is written (`setBlockAndUpdate`, flags 3) and
/// `updatesOnShapeChange` runs. Returns false (`PASS`) for a wire that is neither a cross nor a dot, or when the
/// rebuilt state equals the current one.
pub fn use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let sides = sides_of(state);
    if !is_cross(&sides) && !is_dot(&sides) {
        return false;
    }
    let default = redstone::wire_block().expect("minecraft:redstone_wire").default_state();
    let base = if is_cross(&sides) { default } else { with_sides(default, &[Side::Side; 6]) };
    let base = wire_with_power_fast(base, power(state) as usize);
    let new_state = connection_state(&*server, base, pos);
    if new_state == state {
        return false;
    }
    server.set_block(pos, new_state, 3);
    updates_on_shape_change(server, pos, state, new_state);
    true
}

/// `RedstoneWireBlock.updatesOnShapeChange` (`RedstoneWireBlock`): a
/// horizontal side whose connection flipped, and whose cell is a redstone conductor, pulses that cell's neighbours
/// except the face toward the wire (`updateNeighborsAtExceptFromFacing`).
fn updates_on_shape_change(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, new: BlockState) {
    let (old_sides, new_sides) = (sides_of(old), sides_of(new));
    for &d in HORIZONTAL.iter() {
        let cell = offset(pos, d);
        let conductor = LevelAccess::get_block(&*server, cell).physics().is_redstone_conductor;
        if old_sides[d as usize].connected() != new_sides[d as usize].connected() && conductor {
            crate::neighbor::update_neighbors_at_except_from_facing(server, cell, new.block(), dir::opposite(d));
        }
    }
}

/// `RedstoneWireBlock.getSignal` (RedstoneWireBlock). The vanilla
/// `getDirectSignal` (RedstoneWireBlock) is `shouldSignal ? getSignal : 0`,
/// which this already returns, so callers use it directly.
pub fn get_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    if !should_signal || d == dir::DOWN {
        return 0;
    }
    let own = power(state);
    if own == 0 {
        return 0;
    }
    if d != dir::UP && !sides_of(connection_state(world, state, pos))[dir::opposite(d) as usize].connected() {
        return 0;
    }
    own
}
