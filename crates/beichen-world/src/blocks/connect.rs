//! Connection logic: fences / walls / iron bars+panes / fence gates.
//!
//! Vanilla anchors: `FenceBlock`, `WallBlock`, `IronBarsBlock`,
//! `FenceGateBlock` under `vanilla-reference`.

use super::dir;
use super::{at, is_water_fluid, prop, rect_covered, set, sturdy};
use super::Kind;
use crate::access::LevelAccess;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// `Block.isExceptionForConnection` (Block): leaves, barrier,
/// pumpkins, melons, shulkers never count as solid support for connections.
fn is_exception(name: &str, block: mc_data::block::Block) -> bool {
    matches!(
        name,
        "minecraft:barrier"
            | "minecraft:carved_pumpkin"
            | "minecraft:jack_o_lantern"
            | "minecraft:melon"
            | "minecraft:pumpkin"
    ) || block.is_in_tag("minecraft:leaves")
        || block.is_in_tag("minecraft:shulker_boxes")
}
/// Wooden fences connect to each other, while non-wooden fences (such as
/// `minecraft:nether_brick_fence`) only connect to identical fence blocks.
fn is_same_fence(a: mc_data::block::Block, b: mc_data::block::Block) -> bool {
    a == b
        || (a.is_in_tag("minecraft:wooden_fences") && b.is_in_tag("minecraft:wooden_fences"))
}

/// `FenceGateBlock.connectsToDirection` (FenceGateBlock):
/// the gate's facing axis must equal the connection's clockwise axis —
/// fences connect to the gate's front/back, not its sides.
fn gate_connects_to(state: BlockState, dir_to_neighbor: u8) -> bool {
    let Some(f) = prop(state, "facing").and_then(dir::from_name) else {
        return false;
    };
    dir::axis(f) == dir::axis(dir::clockwise(dir_to_neighbor))
}

/// Fence `connectsTo(state, faceSolid, direction)` (FenceBlock).
fn fence_connects(
    fence: mc_data::block::Block,
    neighbor: BlockState,
    face_solid: bool,
    dir_to_neighbor: u8,
) -> bool {
    let nname = neighbor.block().name();
    let gate = neighbor.block().is_in_tag("minecraft:fence_gates")
        && gate_connects_to(neighbor, dir_to_neighbor);
    (!is_exception(nname, neighbor.block()) && face_solid)
        || is_same_fence(fence, neighbor.block())
        || gate
}

/// `instanceof IronBarsBlock`: the iron bars, the copper bars (`#bars`), the glass pane and every
/// `StainedGlassPaneBlock` (`StainedGlassPaneBlock`), which extends it.
fn is_iron_bars_block(block: mc_data::block::Block) -> bool {
    let name = block.name();
    block.is_in_tag("minecraft:bars") || name == "minecraft:glass_pane" || name.ends_with("_stained_glass_pane")
}

/// Wall `connectsTo` (WallBlock).
fn wall_connects(neighbor: BlockState, face_solid: bool, dir_to_neighbor: u8) -> bool {
    let nname = neighbor.block().name();
    let block = neighbor.block();
    let gate = block.is_in_tag("minecraft:fence_gates") && gate_connects_to(neighbor, dir_to_neighbor);
    block.is_in_tag("minecraft:walls")
        || (!is_exception(nname, block) && face_solid)
        || is_iron_bars_block(block)
        || gate
}

/// `IronBarsBlock.attachsTo` (IronBarsBlock): `!isExceptionForConnection && faceSolid`, or the neighbour is an
/// `IronBarsBlock` instance, or a wall. `instanceof IronBarsBlock` covers `GLASS_PANE` (`Blocks`, plain
/// `IronBarsBlock`), every `StainedGlassPaneBlock` (`StainedGlassPaneBlock`) and the weathering copper bars.
fn bars_connects(neighbor: BlockState, face_solid: bool) -> bool {
    let nname = neighbor.block().name();
    (!is_exception(nname, neighbor.block()) && face_solid)
        || neighbor.block().is_in_tag("minecraft:bars")
        || nname == "minecraft:iron_bars"
        || nname == "minecraft:glass_pane"
        || nname.ends_with("_stained_glass_pane")
        || neighbor.block().is_in_tag("minecraft:walls")
}

/// Compute one fence/bars arm.
fn arm(server: &impl crate::access::ShapeContext, kind: Kind, me: BlockState, d: u8, npos: BlockPos) -> bool {
    let n = at(server, npos);
    let solid = sturdy(server, npos, dir::opposite(d));
    match kind {
        Kind::Fence => fence_connects(me.block(), n, solid, d),
        Kind::Bars => bars_connects(n, solid),
        _ => false,
    }
}
/// Offset a pos by a direction ordinal.
#[inline]
pub fn offset(pos: BlockPos, d: u8) -> BlockPos {
    let (dx, dy, dz) = dir::step(d);
    BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)
}

/// Fence/bars placement + shape: recompute arms from the four neighbors
/// (FenceBlock `getStateForPlacement`/`updateShape`).
pub fn fence_state(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let mut s = me;
    for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        let npos = offset(pos, d);
        let v = arm(server, server.behaviors().kind(me.block()), me, d, npos);
        s = set(s, dir::name(d), if v { "true" } else { "false" });
    }
    if me.property("waterlogged").is_some() {
        s = set(s, "waterlogged", if is_water_fluid(server, pos) { "true" } else { "false" });
    }
    s
}

/// Fence/bars shape update: only the changed horizontal arm
/// (`directionToNeighbour.getAxis().isHorizontal()` → set that arm).
pub fn fence_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
) -> BlockState {
    let _ = neighbor_state;
    if !dir::is_horizontal(dir_to_neighbor) {
        return state;
    }
    let v = arm(server, server.behaviors().kind(state.block()), state, dir_to_neighbor, neighbor_pos);
    set(state, dir::name(dir_to_neighbor), if v { "true" } else { "false" })
}

/// `FenceGateBlock.updateShape` (FenceGateBlock): a neighbour change on the gate's clockwise axis (the axis
/// perpendicular to `facing`) sets `IN_WALL` from that neighbour, or from the cell on its opposite side, being a
/// `minecraft:walls` block. Any other direction keeps the state (`super.updateShape`).
pub fn fence_gate_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let facing_x = matches!(prop(state, "facing"), Some("east") | Some("west"));
    let neighbor_x = match dir_to_neighbor {
        dir::EAST | dir::WEST => true,
        dir::NORTH | dir::SOUTH => false,
        _ => return state,
    };
    if neighbor_x == facing_x {
        return state;
    }
    let wall = |s: BlockState| s.is_in_tag("minecraft:walls");
    let opposite = offset(pos, dir::opposite(dir_to_neighbor));
    let in_wall = wall(neighbor_state) || wall(at(server, opposite));
    set(state, "in_wall", if in_wall { "true" } else { "false" })
}

/// Fence-gate placement: `facing` = horizontal player dir; `in_wall` when a
/// wall sits on the gate's left/right (`FenceGateBlock.getStateForPlacement`
/// + `isWall`).
pub fn gate_state(server: &impl LevelAccess, me: BlockState, pos: BlockPos, yaw: f32) -> BlockState {
    let facing = dir::from_yaw(yaw as f64);
    let mut s = set(me, "facing", dir::name(facing));
    if me.property("in_wall").is_some() {
        let left = offset(pos, dir::counter_clockwise(facing));
        let right = offset(pos, dir::clockwise(facing));
        let wall = |p: BlockPos| at(server, p).block().is_in_tag("minecraft:walls");
        s = set(s, "in_wall", if wall(left) || wall(right) { "true" } else { "false" });
    }
    // `FenceGateBlock.getStateForPlacement` (`FenceGateBlock`): `isOpen = hasNeighborSignal(pos)`, then
    // `OPEN` and `POWERED` both take it.
    let flag = if super::redstone::has_neighbor_signal(server, pos) { "true" } else { "false" };
    for key in ["open", "powered"] {
        if me.property(key).is_some() {
            s = set(s, key, flag);
        }
    }
    s
}
/// Walls: shape test constants. `WallBlock.TEST_SHAPE_POST` =
/// `column(2px, 0..16px)`; `TEST_SHAPES_WALL[dir]` = 2px-wide, 16px-tall,
/// 9px-long arm slabs per horizontal direction (WallBlock).
/// Tests run against the block-above's **collision shapes' DOWN face**,
/// projected onto the XZ plane (voxel units).
/// `topNeighbour.getCollisionShape(level, topPos).getFaceShape(Direction.DOWN)` (WallBlock): only the boxes
/// that lie on the cell's bottom face (`min_y == 0`) count. A raised collision box (a hanging sign's, at y 14/16) gives
/// an empty face and does not cover the wall's side band.
fn above_collision_xz(server: &impl crate::access::ShapeContext, above: BlockPos) -> Vec<[f64; 4]> {
    above_collision_xz_state(server, above, at(server, above))
}

/// The same DOWN-face projection against a captured state (the
/// `neighborState` of an UP shape update), which must not re-read the
/// level's current above block: the updater may already have applied a
/// later state there from the same batch.
fn above_collision_xz_state(
    server: &impl crate::access::ShapeContext,
    above: BlockPos,
    st: BlockState,
) -> Vec<[f64; 4]> {
    let mut rs = Vec::new();
    // The moving piston's collision shape is its block entity's, as vanilla's
    // `getCollisionShape` delegates (`MovingPistonBlock`).
    for b in crate::blocks::support_shape(server, above, st).iter() {
        if b.min_y == 0.0 {
            rs.push([b.min_x * 16.0, b.min_z * 16.0, b.max_x * 16.0, b.max_z * 16.0]);
        }
    }
    rs
}

/// `WallBlock.updateSides/makeWallState`: connected? → TALL when the above
/// shape covers the direction's 2px test band, else LOW; else NONE.
fn wall_side(connected: bool, above: &[[f64; 4]], d: u8) -> &'static str {
    if !connected {
        return "none";
    }
    let band: [f64; 4] = match d {
        dir::NORTH => [7.0, 0.0, 9.0, 9.0],
        dir::SOUTH => [7.0, 7.0, 9.0, 16.0],
        dir::WEST => [0.0, 7.0, 9.0, 9.0],
        _ => [7.0, 7.0, 16.0, 9.0],
    };
    if rect_covered(above, band) { "tall" } else { "low" }
}

/// `WallBlock.shouldRaisePost` (WallBlock): wall-above with
/// `up`, the "hasCorner"/"hasHighWall" rules, else `WALL_POST_OVERRIDE`
/// tag or the covered-post test.
fn should_raise_post(state: BlockState, top_neighbor: BlockState, above: &[[f64; 4]]) -> bool {
    if top_neighbor.block().is_in_tag("minecraft:walls")
        && top_neighbor.property("up") == Some("true")
    {
        return true;
    }
    let side = |k: &str| prop(state, k).unwrap_or("none");
    let (n, e, s, w) = (side("north"), side("east"), side("south"), side("west"));
    let none = |v: &str| v == "none";
    let has_corner = (none(n) && none(s) && none(w) && none(e))
        || (none(n) != none(s))
        || (none(w) != none(e));
    if has_corner {
        return true;
    }
    let has_high = (n == "tall" && s == "tall") || (e == "tall" && w == "tall");
    if has_high {
        return false;
    }
    top_neighbor.block().is_in_tag("minecraft:wall_post_override")
        || rect_covered(above, [7.0, 7.0, 9.0, 9.0])
}

/// Full wall shape recompute from four connection bools + above block
/// (WallBlock private `updateShape`).
fn wall_recompute(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    bools: [bool; 4],
    top_pos: BlockPos,
    top_neighbor: BlockState,
) -> BlockState {
    let above = above_collision_xz(server, top_pos);
    wall_recompute_with_above(state, bools, &above, top_neighbor)
}

/// `WallBlock.makeWallState` against a captured above shape: the tall/low
/// test and the post test run on the `neighborState` the updater captured
/// for this UP update, not on the level's current above block.
fn wall_recompute_with_above(
    state: BlockState,
    bools: [bool; 4],
    above: &[[f64; 4]],
    top_neighbor: BlockState,
) -> BlockState {
    let dirs = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST];
    let mut s = state;
    for (i, d) in dirs.iter().enumerate() {
        s = set(s, dir::name(*d), wall_side(bools[i], above, *d));
    }
    let up = should_raise_post(s, top_neighbor, above);
    set(s, "up", if up { "true" } else { "false" })
}

/// Wall placement (WallBlock `getStateForPlacement`).
pub fn wall_state(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let mut bools = [false; 4];
    let dirs = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST];
    for (i, d) in dirs.iter().enumerate() {
        let npos = offset(pos, *d);
        let n = at(server, npos);
        bools[i] = wall_connects(n, sturdy(server, npos, dir::opposite(*d)), *d);
    }
    let top = offset(pos, dir::UP);
    let s = wall_recompute(server, me, bools, top, at(server, top));
    if me.property("waterlogged").is_some() {
        set(s, "waterlogged", if is_water_fluid(server, pos) { "true" } else { "false" })
    } else {
        s
    }
}

/// Wall shape update (WallBlock `updateShape`).
pub fn wall_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN {
        return state;
    }
    if dir_to_neighbor == dir::UP {
        let bools = [
            prop(state, "north").unwrap_or("none") != "none",
            prop(state, "east").unwrap_or("none") != "none",
            prop(state, "south").unwrap_or("none") != "none",
            prop(state, "west").unwrap_or("none") != "none",
        ];
        // `WallBlock.makeWallState(level, state, pos, neighborState)`: the
        // captured UP neighbour's collision shape drives tall/low and the
        // post test, even if the level's above cell has since moved on.
        let above = above_collision_xz_state(server, neighbor_pos, neighbor_state);
        return wall_recompute_with_above(state, bools, &above, neighbor_state);
    }
    // Only the changed connection is queried, but the current block above
    // determines the height of every connected arm, not just that one.
    let connections = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST].map(|face| {
        if face == dir_to_neighbor {
            wall_connects(neighbor_state, sturdy(server, neighbor_pos, dir::opposite(face)), face)
        } else {
            prop(state, dir::name(face)).unwrap_or("none") != "none"
        }
    });
    let top = offset(pos, dir::UP);
    wall_recompute(server, state, connections, top, at(server, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wooden_fences_do_not_connect_to_nether_brick_fence() {
        let oak = mc_data::block::state_from_name_and_props("minecraft:oak_fence", &[])
            .unwrap()
            .block();
        let spruce = mc_data::block::state_from_name_and_props("minecraft:spruce_fence", &[])
            .unwrap()
            .block();
        let nether = mc_data::block::state_from_name_and_props("minecraft:nether_brick_fence", &[])
            .unwrap()
            .block();
        assert!(is_same_fence(oak, oak));
        assert!(is_same_fence(oak, spruce));
        assert!(is_same_fence(nether, nether));
        assert!(!is_same_fence(oak, nether));
        assert!(!is_same_fence(nether, oak));
    }
}
