//! Port of `PortalShape` plus the
//! `BlockUtil.getLargestRectangleAround` / `getMaxRectangleLocation` helpers
//! `NetherPortalBlock` and `PortalForcer` use (`BlockUtil`).
//!
//! `PortalShape` is a pure value: every entry point takes a
//! `&dyn Fn(BlockPos) -> BlockState` block getter (plus the level's `min_y`
//! for the downward scan bound, `Level.getMinY`), and `create_portal_blocks`
//! takes a writer closure — the host decides which `Level`/`LevelCtx` the
//! reads and writes run against.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::blocks::dir;

/// `PortalShape.MIN_WIDTH` / `MAX_WIDTH` (`PortalShape`).
pub const MIN_WIDTH: i32 = 2;
pub const MAX_WIDTH: i32 = 21;
/// `PortalShape.MIN_HEIGHT` / `MAX_HEIGHT`.
pub const MIN_HEIGHT: i32 = 3;
pub const MAX_HEIGHT: i32 = 21;

/// `Direction.Axis`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    /// Property value (`BlockStateProperties.HORIZONTAL_AXIS`).
    pub fn as_str(self) -> &'static str {
        match self {
            Axis::X => "x",
            Axis::Y => "y",
            Axis::Z => "z",
        }
    }

    /// Parse an `axis` property value.
    pub fn from_str(s: &str) -> Option<Axis> {
        match s {
            "x" => Some(Axis::X),
            "y" => Some(Axis::Y),
            "z" => Some(Axis::Z),
            _ => None,
        }
    }

    /// The `axis` property of `state`, if it has one.
    pub fn of_state(state: BlockState, key: &str) -> Option<Axis> {
        state.property(key).and_then(Axis::from_str)
    }

    /// The `axis` property of a nether-portal state
    /// (`NetherPortalBlock.AXIS` = `HORIZONTAL_AXIS`).
    pub fn of_portal(state: BlockState) -> Option<Axis> {
        // `HORIZONTAL_AXIS` exists on nether portals only; a log's `axis` is a different property (`Axis`, 3 values).
        if state.block().name() != "minecraft:nether_portal" {
            return None;
        }
        Axis::of_state(state, "axis")
    }

    /// `Direction.get(AxisDirection.NEGATIVE, axis)`.
    pub fn negative(self) -> u8 {
        match self {
            Axis::X => dir::WEST,
            Axis::Y => dir::DOWN,
            Axis::Z => dir::NORTH,
        }
    }

    /// `Direction.get(AxisDirection.POSITIVE, axis)`.
    pub fn positive(self) -> u8 {
        match self {
            Axis::X => dir::EAST,
            Axis::Y => dir::UP,
            Axis::Z => dir::SOUTH,
        }
    }

    /// The other horizontal axis (`PortalShape.getRelativePosition`).
    pub fn other_horizontal(self) -> Axis {
        match self {
            Axis::X => Axis::Z,
            _ => Axis::X,
        }
    }
}

/// One detected portal frame (`PortalShape`).
#[derive(Clone, Copy, Debug)]
pub struct PortalShape {
    pub axis: Axis,
    /// `rightDir` — WEST for an X-axis portal, SOUTH for a Z-axis one.
    pub right_dir: u8,
    /// `numPortalBlocks` — portal blocks already inside the frame.
    pub num_portal_blocks: i32,
    /// `bottomLeft` — the frame's bottom-left interior corner.
    pub bottom_left: BlockPos,
    pub height: i32,
    pub width: i32,
}

/// `PortalShape.FRAME` — `state.is(Blocks.OBSIDIAN)`.
#[inline]
pub fn is_frame(state: BlockState) -> bool {
    state.block().name() == "minecraft:obsidian"
}

/// `PortalShape.isEmpty` — air, the fire tag or a nether portal block.
#[inline]
pub fn is_empty(state: BlockState) -> bool {
    if state.is_air() {
        return true;
    }
    matches!(
        state.block().name(),
        "minecraft:fire" | "minecraft:soul_fire" | "minecraft:nether_portal"
    )
}

/// `Blocks.NETHER_PORTAL.defaultBlockState().setValue(AXIS, axis)`.
pub fn portal_state(axis: Axis) -> BlockState {
    let block = Block::from_name("minecraft:nether_portal").expect("nether_portal registered");
    crate::blocks::set(block.default_state(), "axis", axis.as_str())
}

impl PortalShape {
    /// `PortalShape.findEmptyPortalShape` (`PortalShape`).
    pub fn find_empty(
        get: &dyn Fn(BlockPos) -> BlockState,
        min_y: i32,
        pos: BlockPos,
        preferred_axis: Axis,
    ) -> Option<PortalShape> {
        Self::find_portal_shape(get, min_y, pos, preferred_axis, &|s| {
            s.is_valid() && s.num_portal_blocks == 0
        })
    }

    /// `PortalShape.findPortalShape` — preferred axis first, then the other
    /// horizontal axis (`PortalShape`).
    pub fn find_portal_shape(
        get: &dyn Fn(BlockPos) -> BlockState,
        min_y: i32,
        pos: BlockPos,
        preferred_axis: Axis,
        is_valid: &dyn Fn(&PortalShape) -> bool,
    ) -> Option<PortalShape> {
        let first = Self::find_any_shape(get, min_y, pos, preferred_axis);
        if is_valid(&first) {
            return Some(first);
        }
        let other = preferred_axis.other_horizontal();
        let second = Self::find_any_shape(get, min_y, pos, other);
        is_valid(&second).then_some(second)
    }

    /// `PortalShape.findAnyShape` (`PortalShape`).
    pub fn find_any_shape(
        get: &dyn Fn(BlockPos) -> BlockState,
        min_y: i32,
        pos: BlockPos,
        axis: Axis,
    ) -> PortalShape {
        let right_dir = match axis {
            Axis::X => dir::WEST,
            _ => dir::SOUTH,
        };
        let Some(bottom_left) = calculate_bottom_left(get, min_y, right_dir, pos) else {
            return PortalShape { axis, right_dir, num_portal_blocks: 0, bottom_left: pos, width: 0, height: 0 };
        };
        let width = calculate_width(get, bottom_left, right_dir);
        if width == 0 {
            return PortalShape { axis, right_dir, num_portal_blocks: 0, bottom_left, width: 0, height: 0 };
        }
        let (height, num_portal_blocks) = calculate_height(get, bottom_left, right_dir, width);
        PortalShape { axis, right_dir, num_portal_blocks, bottom_left, width, height }
    }

    /// `PortalShape.isValid`.
    pub fn is_valid(&self) -> bool {
        (MIN_WIDTH..=MAX_WIDTH).contains(&self.width)
            && (MIN_HEIGHT..=MAX_HEIGHT).contains(&self.height)
    }

    /// `PortalShape.isComplete` — every interior cell already holds a portal
    /// block.
    pub fn is_complete(&self) -> bool {
        self.is_valid() && self.num_portal_blocks == self.width * self.height
    }

    /// `PortalShape.createPortalBlocks` (`PortalShape`):
    /// `setBlock(pos, portalState, 18)` for every interior cell (18 =
    /// `UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`).
    pub fn create_portal_blocks(&self, write: &mut dyn FnMut(BlockPos, BlockState)) {
        let state = portal_state(self.axis);
        for dy in 0..self.height {
            for dr in 0..self.width {
                let pos = offset(offset(self.bottom_left, dir::UP, dy), self.right_dir, dr);
                write(pos, state);
            }
        }
    }

    /// Every interior cell of the frame (used by the fire-onPlace path to
    /// ignore its own fire blocks).
    pub fn interior(&self) -> impl Iterator<Item = BlockPos> {
        let (bl, width, height, right) = (self.bottom_left, self.width, self.height, self.right_dir);
        (0..height).flat_map(move |dy| {
            (0..width).map(move |dr| offset(offset(bl, dir::UP, dy), right, dr))
        })
    }
}

/// `PortalShape.calculateBottomLeft` (`PortalShape`).
fn calculate_bottom_left(
    get: &dyn Fn(BlockPos) -> BlockState,
    min_y: i32,
    right_dir: u8,
    mut pos: BlockPos,
) -> Option<BlockPos> {
    let bound = pos.y - 21;
    let bound = if bound > min_y { bound } else { min_y };
    while pos.y > bound && is_empty(get(BlockPos::new(pos.x, pos.y - 1, pos.z))) {
        pos = BlockPos::new(pos.x, pos.y - 1, pos.z);
    }
    let left_dir = dir::opposite(right_dir);
    let edge = distance_until_edge_above_frame(get, pos, left_dir) - 1;
    if edge < 0 {
        return None;
    }
    Some(offset(pos, left_dir, edge))
}

/// `PortalShape.calculateWidth`.
fn calculate_width(get: &dyn Fn(BlockPos) -> BlockState, bottom_left: BlockPos, right_dir: u8) -> i32 {
    let width = distance_until_edge_above_frame(get, bottom_left, right_dir);
    if (MIN_WIDTH..=MAX_WIDTH).contains(&width) { width } else { 0 }
}

/// `PortalShape.getDistanceUntilEdgeAboveFrame`.
fn distance_until_edge_above_frame(
    get: &dyn Fn(BlockPos) -> BlockState,
    pos: BlockPos,
    direction: u8,
) -> i32 {
    let mut p = pos;
    for width in 0..=MAX_WIDTH {
        let state = get(p);
        if !is_empty(state) {
            if is_frame(state) {
                return width;
            }
            break;
        }
        let below = get(BlockPos::new(p.x, p.y - 1, p.z));
        if !is_frame(below) {
            break;
        }
        p = offset(p, direction, 1);
    }
    0
}

/// `PortalShape.calculateHeight` + `getDistanceUntilTop` + `hasTopFrame`
/// (`PortalShape`). Returns `(height, portal_block_count)`.
fn calculate_height(
    get: &dyn Fn(BlockPos) -> BlockState,
    bottom_left: BlockPos,
    right_dir: u8,
    width: i32,
) -> (i32, i32) {
    let left = dir::opposite(right_dir);
    let mut portal_blocks = 0;
    let mut height = 0;
    'outer: for h in 0..MAX_HEIGHT {
        let l = offset(offset(bottom_left, dir::UP, h), left, 1);
        if !is_frame(get(l)) {
            break;
        }
        let r = offset(offset(bottom_left, dir::UP, h), right_dir, width);
        if !is_frame(get(r)) {
            break;
        }
        for i in 0..width {
            let p = offset(offset(bottom_left, dir::UP, h), right_dir, i);
            let state = get(p);
            if !is_empty(state) {
                break 'outer;
            }
            if state.block().name() == "minecraft:nether_portal" {
                portal_blocks += 1;
            }
        }
        height = h + 1;
    }
    if (MIN_HEIGHT..=MAX_HEIGHT).contains(&height)
        && has_top_frame(get, bottom_left, right_dir, width, height)
    {
        (height, portal_blocks)
    } else {
        (0, portal_blocks)
    }
}

/// `PortalShape.hasTopFrame`.
fn has_top_frame(
    get: &dyn Fn(BlockPos) -> BlockState,
    bottom_left: BlockPos,
    right_dir: u8,
    width: i32,
    height: i32,
) -> bool {
    for i in 0..width {
        let p = offset(offset(bottom_left, dir::UP, height), right_dir, i);
        if !is_frame(get(p)) {
            return false;
        }
    }
    true
}

/// `BlockPos.relative(direction, n)`.
#[inline]
pub fn offset(pos: BlockPos, direction: u8, n: i32) -> BlockPos {
    let (dx, dy, dz) = dir::step(direction);
    BlockPos::new(pos.x + dx * n, pos.y + dy * n, pos.z + dz * n)
}

/// `BlockPos.relative(direction)`.
#[inline]
pub fn relative(pos: BlockPos, direction: u8) -> BlockPos {
    offset(pos, direction, 1)
}

// ---------------------------------------------------------------------------
// BlockUtil rectangle helpers
// ---------------------------------------------------------------------------

/// `BlockUtil.IntBounds` — inclusive integer range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntBounds {
    pub min: i32,
    pub max: i32,
}

/// `BlockUtil.FoundRectangle` — the largest rectangle of matching blocks
/// around a center, as a corner + two axis sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoundRectangle {
    pub min_corner: BlockPos,
    pub axis1_size: i32,
    pub axis2_size: i32,
}

/// `BlockUtil.getLargestRectangleAround` (`BlockUtil`).
pub fn get_largest_rectangle_around(
    center: BlockPos,
    axis1: Axis,
    limit1: i32,
    axis2: Axis,
    limit2: i32,
    test: &dyn Fn(BlockPos) -> bool,
) -> FoundRectangle {
    let negative1 = axis1.negative();
    let positive1 = axis1.positive();
    let negative2 = axis2.negative();
    let positive2 = axis2.positive();
    let negative_delta1 = get_limit(test, center, negative1, limit1);
    let positive_delta1 = get_limit(test, center, positive1, limit1);
    let center_index1 = negative_delta1;
    let mut bounds_by_axis1 =
        vec![IntBounds { min: 0, max: 0 }; (center_index1 + 1 + positive_delta1) as usize];
    bounds_by_axis1[center_index1 as usize] = IntBounds {
        min: get_limit(test, center, negative2, limit2),
        max: get_limit(test, center, positive2, limit2),
    };
    let center_index2 = bounds_by_axis1[center_index1 as usize].min;

    for i in 1..=negative_delta1 {
        let last = bounds_by_axis1[(center_index1 - (i - 1)) as usize];
        let at = offset(center, negative1, i);
        bounds_by_axis1[(center_index1 - i) as usize] = IntBounds {
            min: get_limit(test, at, negative2, last.min),
            max: get_limit(test, at, positive2, last.max),
        };
    }
    for i in 1..=positive_delta1 {
        let last = bounds_by_axis1[(center_index1 + i - 1) as usize];
        let at = offset(center, positive1, i);
        bounds_by_axis1[(center_index1 + i) as usize] = IntBounds {
            min: get_limit(test, at, negative2, last.min),
            max: get_limit(test, at, positive2, last.max),
        };
    }

    let mut min_axis1 = 0;
    let mut min_axis2 = 0;
    let mut size_axis1 = 0;
    let mut size_axis2 = 0;
    let mut columns = vec![0i32; bounds_by_axis1.len()];
    let mut i2 = center_index2;
    while i2 >= 0 {
        for i1 in 0..bounds_by_axis1.len() {
            let bounds2 = bounds_by_axis1[i1];
            let min2 = center_index2 - bounds2.min;
            let max2 = center_index2 + bounds2.max;
            columns[i1] = if i2 >= min2 && i2 <= max2 { max2 + 1 - i2 } else { 0 };
        }
        let (bounds_axis1, new_size_axis2) = get_max_rectangle_location(&columns);
        let new_size_axis1 = 1 + bounds_axis1.max - bounds_axis1.min;
        if new_size_axis1 * new_size_axis2 > size_axis1 * size_axis2 {
            min_axis1 = bounds_axis1.min;
            min_axis2 = i2;
            size_axis1 = new_size_axis1;
            size_axis2 = new_size_axis2;
        }
        i2 -= 1;
    }

    let d1 = min_axis1 - center_index1;
    let d2 = min_axis2 - center_index2;
    FoundRectangle {
        min_corner: offset_axis(offset_axis(center, axis1, d1), axis2, d2),
        axis1_size: size_axis1,
        axis2_size: size_axis2,
    }
}

/// `BlockPos.relative(axis, delta)` — negative deltas walk the axis'
/// negative direction.
#[inline]
fn offset_axis(pos: BlockPos, axis: Axis, delta: i32) -> BlockPos {
    if delta >= 0 {
        offset(pos, axis.positive(), delta)
    } else {
        offset(pos, axis.negative(), -delta)
    }
}

/// `BlockUtil.getLimit` (`BlockUtil`): counts the cells in `direction` from `pos` while `test` holds,
/// testing the neighbour first. `pos` itself is never tested, so the centre of the rectangle is not counted twice.
fn get_limit(test: &dyn Fn(BlockPos) -> bool, pos: BlockPos, direction: u8, limit: i32) -> i32 {
    let mut max = 0;
    let mut p = pos;
    while max < limit {
        p = relative(p, direction);
        if !test(p) {
            break;
        }
        max += 1;
    }
    max
}

/// `BlockUtil.getMaxRectangleLocation` (`BlockUtil`) — the
/// largest rectangle under a histogram, as `(bounds, height)`.
pub fn get_max_rectangle_location(columns: &[i32]) -> (IntBounds, i32) {
    let mut max_start = 0;
    let mut max_end = 0;
    let mut max_height = 0;
    let mut stack: Vec<usize> = vec![0];

    for column in 1..=columns.len() {
        let height = if column == columns.len() { 0 } else { columns[column] };
        while let Some(&top) = stack.last() {
            let stack_height = columns[top];
            if height >= stack_height {
                stack.push(column);
                break;
            }
            stack.pop();
            let start = stack.last().map(|t| *t as i32 + 1).unwrap_or(0);
            if stack_height * (column as i32 - start) > max_height * (max_end - max_start) {
                max_end = column as i32;
                max_start = start;
                max_height = stack_height;
            }
        }
        if stack.is_empty() {
            stack.push(column);
        }
    }

    (IntBounds { min: max_start, max: max_end - 1 }, max_height)
}

// ---------------------------------------------------------------------------
// Entry/exit placement helpers (NetherPortalBlock)
// ---------------------------------------------------------------------------

/// `PortalShape.getRelativePosition` (`PortalShape`): where in
/// the source portal the entity stood, normalized to 0..1 (`x` = right,
/// `y` = up, `z` = forward offset from the portal plane).
pub fn get_relative_position(
    rectangle: FoundRectangle,
    axis: Axis,
    position: (f64, f64, f64),
    dimensions: (f32, f32),
) -> (f64, f64, f64) {
    let width = rectangle.axis1_size as f64 - dimensions.0 as f64;
    let height = rectangle.axis2_size as f64 - dimensions.1 as f64;
    let bottom_min = rectangle.min_corner;
    let relative_right = if width > 0.0 {
        let bottom_start = axis_coord(bottom_min, axis) as f64 + dimensions.0 as f64 / 2.0;
        inverse_lerp_clamp(axis_coord_f64(position, axis) - bottom_start, 0.0, width)
    } else {
        0.5
    };
    let relative_up = if height > 0.0 {
        inverse_lerp_clamp(position.1 - bottom_min.y as f64, 0.0, height)
    } else {
        0.0
    };
    let forward_axis = axis.other_horizontal();
    let relative_forward =
        axis_coord_f64(position, forward_axis) - (axis_coord(bottom_min, forward_axis) as f64 + 0.5);
    (relative_right, relative_up, relative_forward)
}

/// `Entity.getRelativePortalPosition` (`Entity`): `PortalShape.getRelativePosition` for the entity's
/// position and dimensions, with the override `LivingEntity.resetForwardDirectionOfRelativePortalPosition`
/// (`LivingEntity`) that zeroes the forward offset. `AbstractBoat` and `AbstractMinecart` call the same
/// reset (`AbstractBoat`, `AbstractMinecart`), so `resets_forward_offset` is true for living
/// entities, boats and minecarts (players included); items and other plain entities keep the forward offset.
pub fn entity_relative_position(
    rectangle: FoundRectangle,
    axis: Axis,
    position: (f64, f64, f64),
    dimensions: (f32, f32),
    resets_forward_offset: bool,
) -> (f64, f64, f64) {
    let (right, up, forward) = get_relative_position(rectangle, axis, position, dimensions);
    (right, up, if resets_forward_offset { 0.0 } else { forward })
}

/// `NetherPortalBlock.createDimensionTransition`'s target position
/// (`NetherPortalBlock`): the exit-portal rectangle, its own
/// axis (read from the destination bottom-left block state by the caller),
/// the source portal axis (only for the arrival yaw) and the relative entry
/// offset produce the arrival point. `outputRotation` = 0 when the source
/// and destination portals share an axis, 90 otherwise.
pub fn arrival_position(
    rectangle: FoundRectangle,
    dest_axis: Axis,
    portal_axis: Axis,
    offset: (f64, f64, f64),
    dimensions: (f32, f32),
) -> (f64, f64, f64, f32) {
    let bottom_left = rectangle.min_corner;
    let width = rectangle.axis1_size as f64;
    let height = rectangle.axis2_size as f64;
    let output_rotation = if portal_axis == dest_axis { 0.0 } else { 90.0 };
    let offset_right = dimensions.0 as f64 / 2.0 + (width - dimensions.0 as f64) * offset.0;
    let offset_up = (height - dimensions.1 as f64) * offset.1;
    let offset_forward = 0.5 + offset.2;
    let x_aligned = matches!(dest_axis, Axis::X);
    let x = bottom_left.x as f64 + if x_aligned { offset_right } else { offset_forward };
    let y = bottom_left.y as f64 + offset_up;
    let z = bottom_left.z as f64 + if x_aligned { offset_forward } else { offset_right };
    (x, y, z, output_rotation)
}

fn axis_coord(pos: BlockPos, axis: Axis) -> i32 {
    match axis {
        Axis::X => pos.x,
        Axis::Y => pos.y,
        Axis::Z => pos.z,
    }
}

fn axis_coord_f64(pos: (f64, f64, f64), axis: Axis) -> f64 {
    match axis {
        Axis::X => pos.0,
        Axis::Y => pos.1,
        Axis::Z => pos.2,
    }
}

/// `Mth.inverseLerp(value, a, b)` clamped to 0..1 (`Mth`:
/// `(value - a) / (b - a)` with the degenerate case 0).
fn inverse_lerp_clamp(value: f64, a: f64, b: f64) -> f64 {
    if b - a == 0.0 {
        0.0
    } else {
        ((value - a) / (b - a)).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod portal_axis_tests {
    use super::Axis;
    use mc_data::block::Block;

    /// `NetherPortalBlock.getPortalDestination` reads `HORIZONTAL_AXIS` (`NetherPortalBlock`), which only
    /// portal blocks have. A log's `axis` property is a different property with three values; before the
    /// `minecraft:nether_portal` check, `of_portal` read it, so a log entry became a portal area and offset the arrival.
    #[test]
    fn of_portal_reads_the_axis_of_portal_blocks_only() {
        let log = Block::from_name("minecraft:oak_log").expect("oak_log").default_state();
        assert_eq!(Axis::of_portal(log), None);
        let portal_z = super::portal_state(Axis::Z);
        assert_eq!(Axis::of_portal(portal_z), Some(Axis::Z));
        let portal_x = super::portal_state(Axis::X);
        assert_eq!(Axis::of_portal(portal_x), Some(Axis::X));
    }
}
