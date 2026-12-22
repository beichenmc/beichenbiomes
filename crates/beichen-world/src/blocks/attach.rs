//! Attachment/support logic: torches, face-attached (button/lever/grindstone),
//! ladders, snow layers, doors, trapdoors.
//!
//! Vanilla anchors: `BaseTorchBlock`, `WallTorchBlock`,
//! `FaceAttachedHorizontalDirectionalBlock`, `LadderBlock`,
//! `SnowLayerBlock`, `DoorBlock`, `TrapDoorBlock` under
//! `vanilla-reference`.

use super::connect::offset;
use super::dir;
use super::{at, is_water_fluid, prop, set, sturdy, support_center_down};
use crate::access::LevelAccess;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

/// Plain torch `canSurvive` = `canSupportCenter(below, UP)` minus unstable
/// bottom centers (BaseTorchBlock).
pub fn torch_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    support_center_down(server, BlockPos::new(pos.x, pos.y - 1, pos.z))
}

/// Unlike a standing torch, a wall torch needs a full supporting face.
/// Center support alone incorrectly keeps redstone torches on partial faces.
pub fn wall_torch_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, facing: u8) -> bool {
    let sup = offset(pos, dir::opposite(facing));
    sturdy(server, sup, facing)
}

/// Wall-torch placement: nearest-horizontal looking dir with support
/// (WallTorchBlock `getStateForPlacement` uses
/// `getNearestLookingDirections`).
pub fn wall_torch_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    x_rot: f32,
    replace_clicked: bool,
    clicked_face: u8,
) -> Option<BlockState> {
    for d in dir::nearest_looking_dirs(yaw, x_rot, replace_clicked, clicked_face) {
        if !dir::is_horizontal(d) {
            continue;
        }
        let facing = dir::opposite(d);
        if wall_torch_survives(server, pos, facing) {
            return Some(set(me, "facing", dir::name(facing)));
        }
    }
    None
}

/// `WallSignBlock.getStateForPlacement` (`WallSignBlock`): same
/// loop as wall torches, but survival is `isSolid` on the attached block
/// (not `isFaceSturdy`).
pub fn wall_sign_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    x_rot: f32,
    replace_clicked: bool,
    clicked_face: u8,
) -> Option<BlockState> {
    for d in dir::nearest_looking_dirs(yaw, x_rot, replace_clicked, clicked_face) {
        if !dir::is_horizontal(d) {
            continue;
        }
        let facing = dir::opposite(d);
        let behind = offset(pos, dir::opposite(facing));
        if at(server, behind).physics().solid {
            return Some(set(me, "facing", dir::name(facing)));
        }
    }
    None
}

/// Torch shape: plain pops on DOWN change w/o support; wall pops when the
/// support side changed w/o support (BaseTorchBlock/WallTorchBlock
/// `updateShape`).
pub fn torch_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    match prop(state, "facing") {
        None => {
            if dir_to_neighbor == dir::DOWN && !torch_survives(server, pos) {
                BlockState::AIR
            } else {
                state
            }
        }
        Some(f) => {
            let facing = dir::from_name(f).unwrap_or(dir::NORTH);
            if dir::opposite(dir_to_neighbor) == facing && !wall_torch_survives(server, pos, facing) {
                BlockState::AIR
            } else {
                state
            }
        }
    }
}
/// `getConnectedDirection` (FaceAttachedHorizontalDirectionalBlock):
/// CEILING→DOWN, FLOOR→UP, WALL→facing.
pub fn connected_dir(state: BlockState) -> u8 {
    match prop(state, "face") {
        Some("ceiling") => dir::DOWN,
        Some("floor") => dir::UP,
        _ => prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH),
    }
}

/// `canAttach(level, pos, direction)`: neighbor at `pos+dir` sturdy toward `opposite(dir)`, the `canSurvive` of
/// `FaceAttachedHorizontalDirectionalBlock`. `GrindstoneBlock.canSurvive` overrides it to `true`
/// (`GrindstoneBlock`): a grindstone never pops when its support changes, and every placement of it survives.
pub fn face_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    if state.block().name() == "minecraft:grindstone" {
        return true;
    }
    let cd = connected_dir(state);
    let opp = dir::opposite(cd);
    let sup = offset(pos, opp);
    sturdy(server, sup, cd)
}

/// Placement: try nearest-looking dirs; Y-axis → floor/ceiling + player
/// horizontal facing, else wall + opposite.
pub fn face_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    x_rot: f32,
    replace_clicked: bool,
    clicked_face: u8,
) -> Option<BlockState> {
    let horiz = dir::from_yaw(yaw as f64);
    for d in dir::nearest_looking_dirs(yaw, x_rot, replace_clicked, clicked_face) {
        let cand = if dir::axis(d) == "y" {
            let face = if d == dir::UP { "ceiling" } else { "floor" };
            set(set(me, "face", face), "facing", dir::name(horiz))
        } else {
            set(set(me, "face", "wall"), "facing", dir::name(dir::opposite(d)))
        };
        if face_survives(server, pos, cand) {
            return Some(cand);
        }
    }
    None
}

/// Shape: pop when the connected side changed w/o support.
pub fn face_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    if dir::opposite(connected_dir(state)) == dir_to_neighbor && !face_survives(server, pos, state) {
        BlockState::AIR
    } else {
        state
    }
}
/// `LadderBlock.canSurvive`: neighbor at `pos - facing` sturdy toward
/// `facing` (`canAttachTo`).
pub fn ladder_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, facing: u8) -> bool {
    let sup = offset(pos, dir::opposite(facing));
    sturdy(server, sup, facing)
}

/// Ladder placement: skip dup-on-same-face, then nearest-horizontal loop
/// (LadderBlock `getStateForPlacement`).
pub fn ladder_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    x_rot: f32,
    replace_clicked: bool,
    clicked_face: u8,
) -> Option<BlockState> {
    if !replace_clicked {
        let behind = offset(pos, dir::opposite(clicked_face));
        let behind_state = at(server, behind);
        if behind_state.block() == me.block()
            && prop(behind_state, "facing") == Some(dir::name(clicked_face))
        {
            return None;
        }
    }
    for d in dir::nearest_looking_dirs(yaw, x_rot, replace_clicked, clicked_face) {
        if !dir::is_horizontal(d) {
            continue;
        }
        let facing = dir::opposite(d);
        if ladder_survives(server, pos, facing) {
            let mut s = set(me, "facing", dir::name(facing));
            if me.property("waterlogged").is_some() {
                s = set(s, "waterlogged", if is_water_fluid(server, pos) { "true" } else { "false" });
            }
            return Some(s);
        }
    }
    None
}

/// Ladder shape: pop when the attached side changed w/o support.
pub fn ladder_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if dir::opposite(dir_to_neighbor) == facing && !ladder_survives(server, pos, facing) {
        BlockState::AIR
    } else {
        state
    }
}
/// `SnowLayerBlock.canSurvive`: below not in CANNOT_SUPPORT_SNOW_LAYER;
/// SUPPORT_OVERRIDE_SNOW_LAYER always ok; else full-up-face or snow-8.
pub fn snow_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let b = at(server, below);
    if b.block().is_in_tag("minecraft:cannot_support_snow_layer") {
        return false;
    }
    if b.block().is_in_tag("minecraft:support_override_snow_layer") {
        return true;
    }
    // `SnowLayerBlock.canSurvive` (`SnowLayerBlock`): `isFaceFull` of the below block's collision shape.
    crate::blocks::collision_face_full(server, below, dir::UP)
        || (b.block().name() == "minecraft:snow" && prop(b, "layers") == Some("8"))
}

/// Snow placement: stack when the clicked block is snow < 8, else 1 layer
/// (SnowLayerBlock `getStateForPlacement` + `canBeReplaced`).
pub fn snow_place(
    clicked_block: BlockState,
    replacing_clicked: bool,
    clicked_face: u8,
) -> Option<BlockState> {
    if clicked_block.block().name() == "minecraft:snow" {
        let layers: u32 = prop(clicked_block, "layers").and_then(|v| v.parse().ok()).unwrap_or(1);
        if layers < 8 && (replacing_clicked || clicked_face == dir::UP) {
            return Some(set(clicked_block, "layers", &layers.saturating_add(1).min(8).to_string()));
        }
        if layers >= 8 {
            return None;
        }
    }
    None
}

/// Snow shape: pop when support lost.
pub fn snow_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if snow_survives(server, pos) { state } else { BlockState::AIR }
}
/// `DoorBlock.getHinge`: neighbor-door/solid balance, else click-side test.
fn door_hinge(
    server: &impl LevelAccess,
    pos: BlockPos,
    place_dir: u8,
    click_x: f64,
    click_z: f64,
) -> &'static str {
    let left_d = dir::counter_clockwise(place_dir);
    let right_d = dir::clockwise(place_dir);
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let is_lower_door = |p: BlockPos| {
        let s = at(server, p);
        s.block().is_in_tag("minecraft:doors") && prop(s, "half") == Some("lower")
    };
    let full = |p: BlockPos| at(server, p).physics().is_collision_shape_full_block;
    let left = offset(pos, left_d);
    let right = offset(pos, right_d);
    let left_a = offset(above, left_d);
    let right_a = offset(above, right_d);
    let balance = (if full(left) { -1 } else { 0 })
        + (if full(left_a) { -1 } else { 0 })
        + (if full(right) { 1 } else { 0 })
        + (if full(right_a) { 1 } else { 0 });
    let door_left = is_lower_door(left);
    let door_right = is_lower_door(right);
    if (!door_left || door_right) && balance <= 0 {
        if (!door_right || door_left) && balance >= 0 {
            let (sx, _sy, sz) = dir::step(place_dir);
            let cx = click_x - pos.x as f64;
            let cz = click_z - pos.z as f64;
            let left_side = (sx >= 0 || !(cz < 0.5))
                && (sx <= 0 || !(cz > 0.5))
                && (sz >= 0 || !(cx > 0.5))
                && (sz <= 0 || !(cx < 0.5));
            return if left_side { "left" } else { "right" };
        }
        return "left";
    }
    "right"
}

/// Door placement: returns the LOWER half; caller writes the UPPER half too
/// (`setPlacedBy`: `setBlock(above, half=upper, 3)`).
pub fn door_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    click_x: f64,
    click_z: f64,
) -> Option<BlockState> {
    let facing = dir::from_yaw(yaw as f64);
    let hinge = door_hinge(server, pos, facing, click_x, click_z);
    let mut s = set(me, "facing", dir::name(facing));
    s = set(s, "hinge", hinge);
    s = set(s, "half", "lower");
    // `DoorBlock.getStateForPlacement` (`DoorBlock`): `powered = hasNeighborSignal(pos) ||
    // hasNeighborSignal(pos.above())`, then `POWERED` and `OPEN` both take it (the upper half copies the lower).
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let powered = super::redstone::has_neighbor_signal(server, pos) || super::redstone::has_neighbor_signal(server, above);
    let flag = if powered { "true" } else { "false" };
    for key in ["open", "powered"] {
        if me.property(key).is_some() {
            s = set(s, key, flag);
        }
    }
    Some(s)
}
/// `DoorBlock.updateShape`: vertical half sync + lower support pop.
pub fn door_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let half = prop(state, "half").unwrap_or("lower");
    let is_lower = half == "lower";
    if dir::axis(dir_to_neighbor) != "y" || is_lower != (dir_to_neighbor == dir::UP) {
        if is_lower && dir_to_neighbor == dir::DOWN && !door_survives(server, pos) {
            return BlockState::AIR;
        }
        return state;
    }
    if neighbor_state.block().is_in_tag("minecraft:doors") && prop(neighbor_state, "half") != Some(half) {
        set(neighbor_state, "half", half)
    } else {
        BlockState::AIR
    }
}

/// Lower-half support: sturdy below.
pub fn door_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
}

/// Toggle both halves' `open` (player `use`). Note: vanilla iron doors
/// ignore hand use (redstone only); bots treat all doors as wooden.
pub fn door_toggle(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let open = prop(state, "open") != Some("true");
    let half = prop(state, "half").unwrap_or("lower");
    let other = if half == "lower" {
        BlockPos::new(pos.x, pos.y + 1, pos.z)
    } else {
        BlockPos::new(pos.x, pos.y - 1, pos.z)
    };
    let v = if open { "true" } else { "false" };
    super::place(server, pos, set(state, "open", v));
    let os = at(server, other);
    if os.block().is_in_tag("minecraft:doors") {
        super::place(server, other, set(os, "open", v));
    }
}

/// `TrapDoorBlock.getStateForPlacement`: side-click → facing=clicked face +
/// half from click height; else opposite-horizontal + up/down half.
pub fn trapdoor_place(
    me: BlockState,
    yaw: f32,
    clicked_face: u8,
    replacing_clicked: bool,
    click_y: f64,
    pos_y: i32,
) -> Option<BlockState> {
    let mut s = me;
    if !replacing_clicked && dir::is_horizontal(clicked_face) {
        let half = if click_y - pos_y as f64 > 0.5 { "top" } else { "bottom" };
        s = set(set(s, "facing", dir::name(clicked_face)), "half", half);
    } else {
        let horiz = dir::from_yaw(yaw as f64 + 180.0);
        let half = if clicked_face == dir::UP { "bottom" } else { "top" };
        s = set(set(s, "facing", dir::name(horiz)), "half", half);
    }
    for key in ["open", "powered"] {
        if me.property(key).is_some() {
            s = set(s, key, "false");
        }
    }
    Some(s)
}
