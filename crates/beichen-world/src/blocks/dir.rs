//! Port of `net.minecraft.core.Direction` (26.1) as `u8` ordinals.
//! Wire/data3D order: 0=DOWN 1=UP 2=NORTH 3=SOUTH 4=WEST 5=EAST — the same
//! numbering `BlockHitResult.direction`, `sturdy_faces` bits and vanilla
//! `Direction.get3DDataValue` use.

pub const DOWN: u8 = 0;
pub const UP: u8 = 1;
pub const NORTH: u8 = 2;
pub const SOUTH: u8 = 3;
pub const WEST: u8 = 4;
pub const EAST: u8 = 5;

/// `Direction.values()` iteration order — used by e.g. leaves distance scan.
pub const ALL: [u8; 6] = [DOWN, UP, NORTH, SOUTH, WEST, EAST];

/// `BlockBehaviour.UPDATE_SHAPE_ORDER` (BlockBehaviour).
pub const UPDATE_SHAPE_ORDER: [u8; 6] = [WEST, EAST, NORTH, SOUTH, DOWN, UP];

/// `NeighborUpdater.UPDATE_ORDER` (NeighborUpdater).
pub const UPDATE_ORDER: [u8; 6] = [WEST, EAST, DOWN, UP, NORTH, SOUTH];

const NAMES: [&str; 6] = ["down", "up", "north", "south", "west", "east"];
const AXES: [&str; 6] = ["y", "y", "z", "z", "x", "x"];

#[inline]
pub fn name(d: u8) -> &'static str {
    NAMES[d as usize]
}

#[inline]
pub fn from_name(n: &str) -> Option<u8> {
    NAMES.iter().position(|&x| x == n).map(|i| i as u8)
}

#[inline]
pub fn opposite(d: u8) -> u8 {
    d ^ 1
}

/// `Direction.getClockWise()` — horizontal rotate +90° (N→E→S→W).
#[inline]
pub fn clockwise(d: u8) -> u8 {
    match d {
        NORTH => EAST,
        EAST => SOUTH,
        SOUTH => WEST,
        WEST => NORTH,
        _ => d,
    }
}

/// `Direction.getCounterClockWise()` (N→W→S→E).
#[inline]
pub fn counter_clockwise(d: u8) -> u8 {
    match d {
        NORTH => WEST,
        WEST => SOUTH,
        SOUTH => EAST,
        EAST => NORTH,
        _ => d,
    }
}

/// `Direction.getAxis` → "x"/"y"/"z" (property string form).
#[inline]
pub fn axis(d: u8) -> &'static str {
    AXES[d as usize]
}

/// `Direction.Axis.isHorizontal`.
#[inline]
pub fn is_horizontal(d: u8) -> bool {
    d >= NORTH
}

/// `Direction.getStepX/Y/Z`.
#[inline]
pub fn step(d: u8) -> (i32, i32, i32) {
    match d {
        DOWN => (0, -1, 0),
        UP => (0, 1, 0),
        NORTH => (0, 0, -1),
        SOUTH => (0, 0, 1),
        WEST => (-1, 0, 0),
        _ => (1, 0, 0),
    }
}

/// `Direction.fromYRot` — `by2DDataValue(floor(yaw * 4/360 + 0.5) & 3)`;
/// 2D order is [SOUTH, WEST, NORTH, EAST] (DirectionD_DATA).
#[inline]
pub fn from_yaw(yaw: f64) -> u8 {
    const BY_2D: [u8; 4] = [SOUTH, WEST, NORTH, EAST];
    let idx = ((yaw * 4.0 / 360.0 + 0.5).floor() as i64 & 3) as usize;
    BY_2D[idx]
}

/// `Direction.orderedByNearest(entity)` (Direction) — the six faces
/// sorted by |look| component, used by `getNearestLookingDirection(s)`.
/// `yaw`/`x_rot` are the vanilla view angles in degrees (f32 precision).
pub fn ordered_by_nearest(yaw: f32, x_rot: f32) -> [u8; 6] {
    // `Direction.orderedByNearest` (`Direction`) reads `Mth.sin`/`Mth.cos` (`Mth`), table lookups on
    // the double of the float argument, not libm: near-ties between two horizontal directions break the same way.
    let pitch = x_rot * 0.017_453_292_f32;
    let yaw_r = -yaw * 0.017_453_292_f32;
    let pitch_sin = mc_worldgen::mth::sin(f64::from(pitch));
    let pitch_cos = mc_worldgen::mth::cos(f64::from(pitch));
    let yaw_sin = mc_worldgen::mth::sin(f64::from(yaw_r));
    let yaw_cos = mc_worldgen::mth::cos(f64::from(yaw_r));
    let x_pos = yaw_sin > 0.0;
    let y_pos = pitch_sin < 0.0;
    let z_pos = yaw_cos > 0.0;
    let x_yaw = if x_pos { yaw_sin } else { -yaw_sin };
    let y_mag = if y_pos { -pitch_sin } else { pitch_sin };
    let z_yaw = if z_pos { yaw_cos } else { -yaw_cos };
    let x_mag = x_yaw * pitch_cos;
    let z_mag = z_yaw * pitch_cos;
    let axis_x = if x_pos { EAST } else { WEST };
    let axis_y = if y_pos { UP } else { DOWN };
    let axis_z = if z_pos { SOUTH } else { NORTH };
    if x_yaw > z_yaw {
        if y_mag > x_mag {
            [axis_y, axis_x, axis_z, opposite(axis_z), opposite(axis_x), opposite(axis_y)]
        } else if z_mag > y_mag {
            [axis_x, axis_z, axis_y, opposite(axis_y), opposite(axis_z), opposite(axis_x)]
        } else {
            [axis_x, axis_y, axis_z, opposite(axis_z), opposite(axis_y), opposite(axis_x)]
        }
    } else if y_mag > z_mag {
        [axis_y, axis_z, axis_x, opposite(axis_x), opposite(axis_z), opposite(axis_y)]
    } else if x_mag > y_mag {
        [axis_z, axis_x, axis_y, opposite(axis_y), opposite(axis_x), opposite(axis_z)]
    } else {
        [axis_z, axis_y, axis_x, opposite(axis_x), opposite(axis_y), opposite(axis_z)]
    }
}

/// `BlockPlaceContext.getNearestLookingDirections` — `orderedByNearest`,
/// but when the clicked block isn't being replaced the clicked face's
/// opposite is forced first (BlockPlaceContext).
pub fn nearest_looking_dirs(yaw: f32, x_rot: f32, replace_clicked: bool, clicked_face: u8) -> [u8; 6] {
    let mut dirs = ordered_by_nearest(yaw, x_rot);
    if replace_clicked {
        return dirs;
    }
    let wanted = opposite(clicked_face);
    let mut index = 0usize;
    while index < dirs.len() && dirs[index] != wanted {
        index += 1;
    }
    if index > 0 && index < dirs.len() {
        dirs.copy_within(0..index, 1);
        dirs[0] = wanted;
    }
    dirs
}
