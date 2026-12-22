//! `StructurePiece`, `Direction`, `Rotation`, `Mirror` and the block-state
//! rotate/mirror table used by template placement and piece post-processing.
//!
//! Ports:
//! - `StructurePiece` (580 lines)
//! - `Direction`, `Rotation`,
//!   `Mirror`
//!   plus every block class that overrides them (66 classes; the transforms they
//!   apply are the property table in `rotate_state`/`mirror_state`).

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;

use crate::structure::bounding_box::BoundingBox;
use crate::structure::StructureLevel;

// ---------------------------------------------------------------------------
// Direction
// ---------------------------------------------------------------------------

// The vanilla `Direction`/`Axis` port is shared with the feature module; the
// extra helpers `StructurePiece` needs (2D/3D data values, name lookup, block
// offsets) are inherent methods below.
pub use crate::feature::{Axis, Direction};

impl Direction {
    /// `Direction.from3DDataValue`.
    pub fn from_3d_data_value(v: i32) -> Direction {
        match v {
            0 => Direction::Down,
            1 => Direction::Up,
            2 => Direction::North,
            3 => Direction::South,
            4 => Direction::West,
            _ => Direction::East,
        }
    }

    pub fn get_3d_data_value(self) -> i32 {
        Direction::VALUES.iter().position(|d| *d == self).unwrap() as i32
    }

    /// `Direction.from2DDataValue`: the 2D data
    /// order is SOUTH, WEST, NORTH, EAST.
    pub fn from_2d_data_value(v: i32) -> Direction {
        const BY_2D: [Direction; 4] = [
            Direction::South,
            Direction::West,
            Direction::North,
            Direction::East,
        ];
        BY_2D[((v % 4) + 4) as usize % 4]
    }

    /// `Direction.get2DDataValue`.
    pub fn get_2d_data_value(self) -> i32 {
        match self {
            Direction::South => 0,
            Direction::West => 1,
            Direction::North => 2,
            Direction::East => 3,
            _ => -1,
        }
    }

    /// `Direction.Plane.HORIZONTAL.getRandomDirection`.
    pub fn random_horizontal(random: &mut dyn crate::feature::Rng) -> Direction {
        Direction::get_random_horizontal(random)
    }

    /// `StringRepresentable` name lookup (inverse of `name`).
    pub fn from_name(name: &str) -> Option<Direction> {
        Direction::VALUES.iter().copied().find(|d| d.name() == name)
    }

    /// `BlockPos.relative(Direction)`.
    pub fn relative(self, pos: mc_data::math::BlockPos) -> mc_data::math::BlockPos {
        let (dx, dy, dz) = self.step();
        mc_data::math::BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)
    }
}

// ---------------------------------------------------------------------------
// Rotation / Mirror
// ---------------------------------------------------------------------------

/// `Rotation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rotation {
    None = 0,
    Clockwise90 = 1,
    Clockwise180 = 2,
    CounterClockwise90 = 3,
}

impl Rotation {
    pub const ALL: [Rotation; 4] = [
        Rotation::None,
        Rotation::Clockwise90,
        Rotation::Clockwise180,
        Rotation::CounterClockwise90,
    ];

    pub fn from_index(v: i32) -> Rotation {
        Rotation::ALL[((v % 4) + 4) as usize % 4]
    }

    /// `Rotation.rotate(Direction)`.
    pub fn rotate_direction(self, direction: Direction) -> Direction {
        if direction.axis() == Axis::Y {
            return direction;
        }
        match self {
            Rotation::Clockwise90 => direction.get_clockwise(),
            Rotation::Clockwise180 => direction.opposite(),
            Rotation::CounterClockwise90 => direction.get_counter_clockwise(),
            Rotation::None => direction,
        }
    }

    /// `Rotation.rotate(int, int)`.
    pub fn rotate_index(self, rotation: i32, steps: i32) -> i32 {
        match self {
            Rotation::Clockwise90 => (rotation + steps / 4) % steps,
            Rotation::Clockwise180 => (rotation + steps / 2) % steps,
            Rotation::CounterClockwise90 => (rotation + steps * 3 / 4) % steps,
            Rotation::None => rotation,
        }
    }

    /// `Rotation.getRotated`.
    pub fn get_rotated(self, rot: Rotation) -> Rotation {
        Rotation::from_index((self as i32) + (rot as i32))
    }

    /// `Rotation.getRandom`.
    pub fn random(random: &mut mc_random::WorldgenRandom) -> Rotation {
        Rotation::ALL[random.next_int_bound(4) as usize]
    }

    pub fn get_serialized_name(self) -> &'static str {
        match self {
            Rotation::None => "none",
            Rotation::Clockwise90 => "clockwise_90",
            Rotation::Clockwise180 => "180",
            Rotation::CounterClockwise90 => "counterclockwise_90",
        }
    }
}

/// `Mirror`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mirror {
    None,
    LeftRight,
    FrontBack,
}

impl Mirror {
    pub const ALL: [Mirror; 3] = [Mirror::None, Mirror::LeftRight, Mirror::FrontBack];

    pub fn from_index(v: i32) -> Mirror {
        Mirror::ALL[((v % 3) + 3) as usize % 3]
    }

    /// `Mirror.mirror(Direction)`: `FRONT_BACK` inverts
    /// X-facing directions (EAST↔WEST), `LEFT_RIGHT` inverts Z-facing ones
    /// (NORTH↔SOUTH).
    pub fn mirror_direction(self, direction: Direction) -> Direction {
        match self {
            Mirror::FrontBack if direction.axis() == Axis::X => direction.opposite(),
            Mirror::LeftRight if direction.axis() == Axis::Z => direction.opposite(),
            _ => direction,
        }
    }

    /// `Mirror.getRotation(Direction)`: the equivalent
    /// rotation (`FRONT_BACK` + X-facing and `LEFT_RIGHT` + Z-facing are 180°,
    /// everything else is identity). `DoorBlock.mirror`
    ///  applies this instead of `mirror(Direction)`.
    pub fn get_rotation(self, direction: Direction) -> Rotation {
        match self {
            Mirror::FrontBack if direction.axis() == Axis::X => Rotation::Clockwise180,
            Mirror::LeftRight if direction.axis() == Axis::Z => Rotation::Clockwise180,
            _ => Rotation::None,
        }
    }

    /// `Mirror.mirror(int rotation, int steps)`.
    pub fn mirror_index(self, rotation: i32, steps: i32) -> i32 {
        let half_steps = steps / 2;
        let corrected = if rotation > half_steps {
            rotation - steps
        } else {
            rotation
        };
        match self {
            Mirror::LeftRight => (half_steps - corrected + steps) % steps,
            Mirror::FrontBack => (steps - corrected) % steps,
            Mirror::None => rotation,
        }
    }

    /// `Mirror.getRandom`.
    pub fn random(random: &mut mc_random::WorldgenRandom) -> Mirror {
        Mirror::ALL[random.next_int_bound(3) as usize]
    }

    /// `Mirror.rotation()` → `Rotation` with the same effect on
    /// horizontal directions.
    pub fn as_rotation(self) -> Rotation {
        match self {
            Mirror::None => Rotation::None,
            Mirror::FrontBack => Rotation::Clockwise180,
            Mirror::LeftRight => Rotation::None,
        }
    }

    pub fn get_serialized_name(self) -> &'static str {
        match self {
            Mirror::None => "none",
            Mirror::LeftRight => "left_right",
            Mirror::FrontBack => "front_back",
        }
    }
}

// ---------------------------------------------------------------------------
// Block state rotate / mirror
// ---------------------------------------------------------------------------

/// `BlockStateProperties.ROTATION_16`: 16 steps.
const ROTATION_16_STEPS: i32 = 16;

/// Blocks whose vanilla class declares neither `rotate` nor `mirror`. Their
/// classes extend `Block` (`ChorusPlantBlock` extends `PipeBlock`, `FireBlock`
/// extends `BaseFireBlock`, the speleothems extend `SpeleothemBlock`), and
/// `BlockBehaviour` returns the state unchanged for both.
const NO_ROTATE_OR_MIRROR_OVERRIDE: &[&str] = &[
    "minecraft:chorus_plant",
    "minecraft:fire",
    "minecraft:pointed_dripstone",
    "minecraft:sulfur_spike",
];

/// Apply `BlockStateBase.rotate(Rotation)`.
///
/// Vanilla dispatches to a per-block override; the 66 overrides all rotate a
/// small, fixed property set. This table implements those transforms by
/// property name (`BlockStateProperties`), which is exactly what the overrides
/// do:
/// - `facing`/`horizontal_facing` (`HorizontalDirectionalBlock.rotate`), `axis` (`RotatedPillarBlock`),
///   `rotation` (`BlockStateProperties.ROTATION_16`),
///   `orientation` (`FrontAndTop`), `face` (`AttachFace`),
///   `north/east/south/west` (`CrossCollisionBlock.rotate`,
///   `HugeMushroomBlock`, `MultifaceBlock`), `up/down`,
///   `shape` (`RailBlock.rotate`), `bell_attachment` (`BellBlock`),
///   `slot_*_occupied` (`ChiseledBookShelfBlock`), `tilt`.
pub fn rotate_state(state: BlockState, rotation: Rotation) -> BlockState {
    let slot = match rotation {
        Rotation::None => return state,
        Rotation::Clockwise90 => 0,
        Rotation::Clockwise180 => 1,
        Rotation::CounterClockwise90 => 2,
    };
    static CACHE: std::sync::LazyLock<Box<[[std::sync::atomic::AtomicU16; 3]]>> =
        std::sync::LazyLock::new(|| {
            let n = BlockState::count();
            (0..n)
                .map(|_| {
                    [
                        std::sync::atomic::AtomicU16::new(u16::MAX),
                        std::sync::atomic::AtomicU16::new(u16::MAX),
                        std::sync::atomic::AtomicU16::new(u16::MAX),
                    ]
                })
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
    let idx = state.0 as usize;
    if let Some(row) = CACHE.get(idx) {
        let cached = row[slot].load(std::sync::atomic::Ordering::Relaxed);
        if cached != u16::MAX {
            return BlockState(cached);
        }
        let computed = rotate_state_slow(state, rotation);
        row[slot].store(computed.0, std::sync::atomic::Ordering::Relaxed);
        return computed;
    }
    rotate_state_slow(state, rotation)
}

#[cold]
fn rotate_state_slow(state: BlockState, rotation: Rotation) -> BlockState {
    if rotation == Rotation::None || NO_ROTATE_OR_MIRROR_OVERRIDE.contains(&state.block().name()) {
        return state;
    }
    let mut out = state;
    for (key, value) in &state.properties() {
        let new_value: Option<String> = match *key {
            "facing" | "horizontal_facing" | "vertical_direction" => {
                Direction::from_name(value).map(|d| rotation.rotate_direction(d).name().to_string())
            }
            "axis" => match *value {
                // `RotatedPillarBlock.rotate`: the 90° rotations swap X and Z,
                // the 180° rotation and `NONE` leave the axis alone.
                "x" if rotation != Rotation::Clockwise180 => Some("z".to_string()),
                "z" if rotation != Rotation::Clockwise180 => Some("x".to_string()),
                _ => None,
            },
            "rotation" => value
                .parse::<i32>()
                .ok()
                .map(|v| rotation.rotate_index(v, ROTATION_16_STEPS).to_string()),
            "north" | "east" | "south" | "west" => {
                // The four booleans permute with the horizontal rotation; the
                // *name* stays and the value moves between the four keys, so
                // this is handled after the loop (below).
                None
            }
            "up" | "down" => None,
            "shape" => {
                // `RailBlock.rotate` and
                // `RailShape.rotate`; stairs `shape` is NOT rotated
                // (`StairBlock` only rotates FACING).
                rail_shape_rotate(value, rotation).map(str::to_string)
            }
            "orientation" => orientation_rotate(value, rotation),
            "face" => match *value {
                "floor" | "ceiling" => None,
                "wall" => None,
                _ => None,
            },
            "bell_attachment" => match *value {
                "floor" | "ceiling" => None,
                "single_wall" => Some("single_wall".to_string()),
                "double_wall" => Some("double_wall".to_string()),
                _ => None,
            },
            "tilt" => None,
            _ => None,
        };
        if let Some(new_value) = new_value {
            if let Some(s) = out.with_property(key, &new_value) {
                out = s;
            }
        }
    }
    // Side permutation: `CrossCollisionBlock.rotate` and its siblings (see `side_turn_perm`).
    out = permute_sides(out, side_turn_perm(rotation));
    out
}

/// `Mirror.mirror(BlockState)`.
pub fn mirror_state(state: BlockState, mirror: Mirror) -> BlockState {
    let slot = match mirror {
        Mirror::None => return state,
        Mirror::LeftRight => 0,
        Mirror::FrontBack => 1,
    };
    static CACHE: std::sync::LazyLock<Box<[[std::sync::atomic::AtomicU16; 2]]>> =
        std::sync::LazyLock::new(|| {
            let n = BlockState::count();
            (0..n)
                .map(|_| {
                    [
                        std::sync::atomic::AtomicU16::new(u16::MAX),
                        std::sync::atomic::AtomicU16::new(u16::MAX),
                    ]
                })
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
    let idx = state.0 as usize;
    if let Some(row) = CACHE.get(idx) {
        let cached = row[slot].load(std::sync::atomic::Ordering::Relaxed);
        if cached != u16::MAX {
            return BlockState(cached);
        }
        let computed = mirror_state_slow(state, mirror);
        row[slot].store(computed.0, std::sync::atomic::Ordering::Relaxed);
        return computed;
    }
    mirror_state_slow(state, mirror)
}

#[cold]
fn mirror_state_slow(state: BlockState, mirror: Mirror) -> BlockState {
    if mirror == Mirror::None || NO_ROTATE_OR_MIRROR_OVERRIDE.contains(&state.block().name()) {
        return state;
    }
    // `AnvilBlock` overrides only `rotate`, so its mirror is the
    // identity from `BlockBehaviour.mirror`.
    if matches!(state.block().name(), "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil") {
        return state;
    }
    // `StairBlock.mirror` acts only when the facing lies on the
    // mirror's axis: LEFT_RIGHT on a Z-facing stair, FRONT_BACK on an X-facing one. Any other
    // facing falls through to `BlockBehaviour.mirror`, the identity.
    // A stair under LEFT_RIGHT with an east/west facing keeps its facing.
    if let Some(shape) = state.property("shape") {
        if matches!(shape, "straight" | "inner_left" | "inner_right" | "outer_left" | "outer_right") {
            let on_mirror_axis = match (mirror, state.property("facing")) {
                (Mirror::LeftRight, Some("north" | "south")) => true,
                (Mirror::FrontBack, Some("east" | "west")) => true,
                _ => false,
            };
            if !on_mirror_axis {
                return state;
            }
            return rotate_state(state, Rotation::Clockwise180)
                .with_property("shape", stairs_mirror_shape(shape, mirror))
                .expect("stairs shape is a valid property value");
        }
    }
    let mut out = state;
    for (key, value) in &state.properties() {
        let new_value: Option<String> = match *key {
            "facing" | "horizontal_facing" | "vertical_direction" => {
                Direction::from_name(value).map(|d| mirror.mirror_direction(d).name().to_string())
            }
            "axis" => None,
            // `BannerBlock.mirror`, `SkullBlock.mirror`,
            // `StandingSignBlock.mirror`, `CeilingHangingSignBlock.mirror`:
            // `state.setValue(ROTATION, mirror.mirror(value, 16))`
            // skulls use `ROTATIONS = 16` too
            "rotation" => value
                .parse::<i32>()
                .ok()
                .map(|v| mirror.mirror_index(v, ROTATION_16_STEPS).to_string()),
            "north" | "east" | "south" | "west" => None,
            "shape" => rail_shape_mirror(value, mirror).map(str::to_string),
            "orientation" => orientation_mirror(value, mirror),
            // `DoorBlock.mirror`: any mirror but NONE
            // rotates the facing and cycles HINGE, FRONT_BACK included.
            "hinge" => match *value {
                "left" => Some("right".to_string()),
                "right" => Some("left".to_string()),
                _ => None,
            },
            _ => None,
        };
        if let Some(new_value) = new_value {
            if let Some(s) = out.with_property(key, &new_value) {
                out = s;
            }
        }
    }
    out = permute_sides(out, side_flip_perm(mirror));
    out
}

/// `StairBlock.mirror` shape swaps: LEFT_RIGHT swaps the outer
/// shapes and the inner ones; FRONT_BACK swaps only the outer ones. STRAIGHT is kept.
fn stairs_mirror_shape(shape: &'static str, mirror: Mirror) -> &'static str {
    match (mirror, shape) {
        (Mirror::LeftRight, "outer_left") => "outer_right",
        (Mirror::LeftRight, "outer_right") => "outer_left",
        (Mirror::LeftRight, "inner_left") => "inner_right",
        (Mirror::LeftRight, "inner_right") => "inner_left",
        (Mirror::FrontBack, "outer_left") => "outer_right",
        (Mirror::FrontBack, "outer_right") => "outer_left",
        _ => shape,
    }
}

/// Side properties of the multi-side blocks in `[north, east, south, west]` order:
/// `north..west`, booleans on fences, panes, vines, tripwire, mushroom blocks and
/// multiface, `WallSide` on walls; or the pale moss carpet's `north_wall..west_wall`
fn side_keys(state: BlockState) -> Option<[&'static str; 4]> {
    if state.property("north").is_some() {
        Some(["north", "east", "south", "west"])
    } else if state.property("north_wall").is_some() {
        Some(["north_wall", "east_wall", "south_wall", "west_wall"])
    } else {
        None
    }
}

/// Moves the four side values, `new[i] = old[perm[i]]` in `[N, E, S, W]` order.
/// Booleans, `WallSide` values, and `RedstoneSide` (`RedStoneWireBlock.rotate`, permutes its four sides exactly like
/// `CrossCollisionBlock.rotate`) all take part.
fn permute_sides(state: BlockState, perm: [usize; 4]) -> BlockState {
    let Some(keys) = side_keys(state) else {
        return state;
    };
    let old = keys.map(|k| state.property(k).expect("side property"));
    if !old.iter().all(|v| {
        matches!(
            *v,
            "true" | "false" | "none" | "low" | "tall" | "side" | "up"
        )
    }) {
        return state;
    }
    keys.iter()
        .enumerate()
        .fold(state, |out, (i, key)| out.with_property(key, old[perm[i]]).expect("valid side value"))
}

/// Source side for each `[N, E, S, W]` after `rotation`. `CrossCollisionBlock.rotate`
///  and the same permutation in `WallBlock.rotate`
/// `VineBlock.rotate`,
/// `TripWireBlock.rotate`, `MossyCarpetBlock.rotate`: CLOCKWISE_90 moves the west
/// side to north.
fn side_turn_perm(rotation: Rotation) -> [usize; 4] {
    match rotation {
        Rotation::None => [0, 1, 2, 3],
        Rotation::Clockwise90 => [3, 0, 1, 2],
        Rotation::Clockwise180 => [2, 3, 0, 1],
        Rotation::CounterClockwise90 => [1, 2, 3, 0],
    }
}

/// `CrossCollisionBlock.mirror`: LEFT_RIGHT
/// swaps north with south, FRONT_BACK swaps east with west.
fn side_flip_perm(mirror: Mirror) -> [usize; 4] {
    match mirror {
        Mirror::None => [0, 1, 2, 3],
        Mirror::LeftRight => [2, 1, 0, 3],
        Mirror::FrontBack => [0, 3, 2, 1],
    }
}


/// `BaseRailBlock.rotate(RailShape, Rotation)`.
/// A shape the vanilla switch does not list keeps its value (`north_south` and
/// `east_west` under CLOCKWISE_180 are two such).
pub fn rail_shape_rotate(shape: &str, rotation: Rotation) -> Option<&'static str> {
    Some(match (shape, rotation) {
        ("ascending_east", Rotation::Clockwise90) => "ascending_south",
        ("ascending_west", Rotation::Clockwise90) => "ascending_north",
        ("ascending_north", Rotation::Clockwise90) => "ascending_east",
        ("ascending_south", Rotation::Clockwise90) => "ascending_west",
        ("north_south", Rotation::Clockwise90) => "east_west",
        ("east_west", Rotation::Clockwise90) => "north_south",
        ("south_east", Rotation::Clockwise90) => "south_west",
        ("south_west", Rotation::Clockwise90) => "north_west",
        ("north_west", Rotation::Clockwise90) => "north_east",
        ("north_east", Rotation::Clockwise90) => "south_east",
        ("ascending_east", Rotation::CounterClockwise90) => "ascending_north",
        ("ascending_west", Rotation::CounterClockwise90) => "ascending_south",
        ("ascending_north", Rotation::CounterClockwise90) => "ascending_west",
        ("ascending_south", Rotation::CounterClockwise90) => "ascending_east",
        ("north_south", Rotation::CounterClockwise90) => "east_west",
        ("east_west", Rotation::CounterClockwise90) => "north_south",
        ("south_east", Rotation::CounterClockwise90) => "north_east",
        ("south_west", Rotation::CounterClockwise90) => "south_east",
        ("north_west", Rotation::CounterClockwise90) => "south_west",
        ("north_east", Rotation::CounterClockwise90) => "north_west",
        ("ascending_east", Rotation::Clockwise180) => "ascending_west",
        ("ascending_west", Rotation::Clockwise180) => "ascending_east",
        ("ascending_north", Rotation::Clockwise180) => "ascending_south",
        ("ascending_south", Rotation::Clockwise180) => "ascending_north",
        ("south_east", Rotation::Clockwise180) => "north_west",
        ("south_west", Rotation::Clockwise180) => "north_east",
        ("north_west", Rotation::Clockwise180) => "south_east",
        ("north_east", Rotation::Clockwise180) => "south_west",
        _ => return None,
    })
}

/// `BaseRailBlock.mirror(RailShape, Mirror)`:
/// LEFT_RIGHT inverts Z (the north/south-facing shapes), FRONT_BACK inverts X
/// (the east/west-facing ones). Unlisted shapes keep their value.
pub fn rail_shape_mirror(shape: &str, mirror: Mirror) -> Option<&'static str> {
    Some(match (shape, mirror) {
        ("ascending_north", Mirror::LeftRight) => "ascending_south",
        ("ascending_south", Mirror::LeftRight) => "ascending_north",
        ("south_east", Mirror::LeftRight) => "north_east",
        ("south_west", Mirror::LeftRight) => "north_west",
        ("north_west", Mirror::LeftRight) => "south_west",
        ("north_east", Mirror::LeftRight) => "south_east",
        ("ascending_east", Mirror::FrontBack) => "ascending_west",
        ("ascending_west", Mirror::FrontBack) => "ascending_east",
        ("south_east", Mirror::FrontBack) => "south_west",
        ("south_west", Mirror::FrontBack) => "south_east",
        ("north_west", Mirror::FrontBack) => "north_east",
        ("north_east", Mirror::FrontBack) => "north_west",
        _ => return None,
    })
}

/// `FrontAndTop.getRotated`: the `orientation`
/// property value is the serialized `FrontAndTop` name, `"<front>_<top>"`
fn orientation_rotate(value: &str, rotation: Rotation) -> Option<String> {
    let (front, top) = split_orientation(value)?;
    Some(format!(
        "{}_{}",
        rotation.rotate_direction(front).name(),
        rotation.rotate_direction(top).name()
    ))
}

fn orientation_mirror(value: &str, mirror: Mirror) -> Option<String> {
    let (front, top) = split_orientation(value)?;
    Some(format!(
        "{}_{}",
        mirror.mirror_direction(front).name(),
        mirror.mirror_direction(top).name()
    ))
}

fn split_orientation(value: &str) -> Option<(Direction, Direction)> {
    let (front, top) = value.split_once('_')?;
    Some((Direction::from_name(front)?, Direction::from_name(top)?))
}

// ---------------------------------------------------------------------------
// StructurePiece
// ---------------------------------------------------------------------------

/// `StructurePieceAccessor`.
pub trait StructurePieceAccessor {
    fn add_piece(&mut self, piece: Box<dyn StructurePiece>);
    fn find_collision_piece(&self, box_: &BoundingBox) -> Option<usize>;
}

/// `StructurePiece.BlockSelector`, used by
/// `generateBox(..., BlockSelector)`.
pub trait BlockSelector {
    fn next(
        &mut self,
        random: &mut mc_random::WorldgenRandom,
        world_x: i32,
        world_y: i32,
        world_z: i32,
        is_edge: bool,
    );
    fn get_next(&self) -> BlockState;
}

/// `StructurePiece`. Every structure piece
/// implements `post_process`; `add_children` has a no-op default
///
/// `Send`: structure starts are cached and placed on the live generator's
/// worker threads (W9); pieces carry `Cell`/`RefCell` state from the Java
/// port, so a start is wrapped in its own mutex (one placement at a time)
/// rather than made `Sync`.
pub trait StructurePiece: Send {
    /// The piece's shared state (`boundingBox`, `orientation`, `mirror`,
    /// `rotation`, `genDepth`).
    fn state(&self) -> &PieceState;
    fn state_mut(&mut self) -> &mut PieceState;
    fn get_type_name(&self) -> &'static str;
    fn get_bounding_box(&self) -> &BoundingBox {
        &self.state().bounding_box
    }
    fn get_bounding_box_mut(&mut self) -> &mut BoundingBox {
        &mut self.state_mut().bounding_box
    }
    /// The box as vanilla reads it after `postProcess`. Scattered-feature
    /// pieces move their box in `postProcess` (`ScatteredFeaturePiece`'s
    /// `updateHeightPositionToLowestGroundHeight`), and `StructureStart`
    ///  and `afterPlace` read that moved box.
    fn live_bounding_box(&self) -> BoundingBox {
        *self.get_bounding_box()
    }
    fn get_gen_depth(&self) -> i32 {
        self.state().gen_depth
    }
    fn set_gen_depth(&mut self, depth: i32) {
        self.state_mut().gen_depth = depth;
    }
    fn get_orientation(&self) -> Option<Direction> {
        self.state().orientation
    }
    fn set_orientation(&mut self, orientation: Option<Direction>) {
        self.state_mut().set_orientation(orientation);
    }
    fn get_rotation(&self) -> Rotation {
        self.state().rotation
    }
    fn get_mirror(&self) -> Mirror {
        self.state().mirror
    }
    /// `StructurePiece.postProcess`.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
        chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    );
    /// `StructurePiece.addChildren`.
    fn add_children(
        &self,
        _start_piece: &dyn StructurePiece,
        _accessor: &mut dyn StructurePieceAccessor,
        _random: &mut mc_random::WorldgenRandom,
    ) {
    }
    /// `StructurePiece.move`.
    fn move_piece(&mut self, dx: i32, dy: i32, dz: i32) {
        self.get_bounding_box_mut().move_by(dx, dy, dz);
    }
    /// `StructurePiece.addAdditionalSaveData`.
    fn save_extra(&self, _tag: &mut Compound) {}
    /// `PoolElementStructurePiece` view for `Beardifier.forStructuresInChunk`
    /// `None` for non-pool pieces, which the
    /// beardifier treats as rigid with a zero ground-level delta.
    fn as_pool_element(&self) -> Option<&dyn crate::structure::pool::PoolElementInfo> {
        None
    }
    /// `StructurePiece.canBeReplaced`.
    fn can_be_replaced(
        &self,
        _level: &dyn StructureLevel,
        _x: i32,
        _y: i32,
        _z: i32,
        _chunk_bb: &BoundingBox,
    ) -> bool {
        true
    }
    /// `StructurePiece.isCloseToChunk`.
    fn is_close_to_chunk(&self, pos: ChunkPos, distance: i32) -> bool {
        piece_is_close_to_chunk(self.state(), pos, distance)
    }
    /// `StructurePiece.getLocatorPosition`.
    fn locator_position(&self) -> BlockPos {
        piece_locator_position(self.state())
    }
    /// `StructurePiece.getWorldPos`.
    fn world_pos(&self, x: i32, y: i32, z: i32) -> BlockPos {
        piece_world_pos(self.state(), x, y, z)
    }
    /// `StructurePiece.placeBlock`.
    #[allow(clippy::too_many_arguments)]
    fn place_block(
        &mut self,
        level: &mut dyn StructureLevel,
        block_state: BlockState,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = self.state().clone();
        place_block_impl(
            &state,
            level,
            block_state,
            x,
            y,
            z,
            chunk_bb,
            |lvl, x, y, z| self.can_be_replaced(lvl, x, y, z, chunk_bb),
        );
    }
    /// `StructurePiece.getBlock`.
    fn get_block(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> BlockState {
        piece_get_block(self.state(), level, x, y, z, chunk_bb)
    }
    /// `StructurePiece.isInterior`.
    fn is_interior(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> bool {
        piece_is_interior(self.state(), level, x, y, z, chunk_bb)
    }
    /// `StructurePiece.generateAirBox`.
    fn generate_air_box(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    self.place_block(level, BlockState::AIR, x, y, z, chunk_bb);
                }
            }
        }
    }
    /// `StructurePiece.generateBox(..., edge, fill, skipAir)`
    #[allow(clippy::too_many_arguments)]
    fn generate_box(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        edge_block: BlockState,
        fill_block: BlockState,
        skip_air: bool,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    if skip_air && self.get_block(level, x, y, z, chunk_bb).is_air() {
                        continue;
                    }
                    if y != y0 && y != y1 && x != x0 && x != x1 && z != z0 && z != z1 {
                        self.place_block(level, fill_block, x, y, z, chunk_bb);
                    } else {
                        self.place_block(level, edge_block, x, y, z, chunk_bb);
                    }
                }
            }
        }
    }
    /// `StructurePiece.generateBox(BoundingBox,...)`.
    #[allow(clippy::too_many_arguments)]
    fn generate_box_bb(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        box_bb: &BoundingBox,
        edge_block: BlockState,
        fill_block: BlockState,
        skip_air: bool,
    ) {
        self.generate_box(
            level,
            chunk_bb,
            box_bb.min_x,
            box_bb.min_y,
            box_bb.min_z,
            box_bb.max_x,
            box_bb.max_y,
            box_bb.max_z,
            edge_block,
            fill_block,
            skip_air,
        );
    }
    /// `StructurePiece.generateBox(..., BlockSelector)`
    #[allow(clippy::too_many_arguments)]
    fn generate_box_selector(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        skip_air: bool,
        random: &mut mc_random::WorldgenRandom,
        selector: &mut dyn BlockSelector,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    if skip_air && self.get_block(level, x, y, z, chunk_bb).is_air() {
                        continue;
                    }
                    selector.next(
                        random,
                        x,
                        y,
                        z,
                        y == y0 || y == y1 || x == x0 || x == x1 || z == z0 || z == z1,
                    );
                    let next = selector.get_next();
                    self.place_block(level, next, x, y, z, chunk_bb);
                }
            }
        }
    }
    /// `StructurePiece.generateMaybeBox`.
    #[allow(clippy::too_many_arguments)]
    fn generate_maybe_box(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        probability: f32,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        edge_block: BlockState,
        fill_block: BlockState,
        skip_air: bool,
        has_to_be_inside: bool,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    if random.next_float() > probability {
                        continue;
                    }
                    if skip_air && self.get_block(level, x, y, z, chunk_bb).is_air() {
                        continue;
                    }
                    if has_to_be_inside && !self.is_interior(level, x, y, z, chunk_bb) {
                        continue;
                    }
                    if y != y0 && y != y1 && x != x0 && x != x1 && z != z0 && z != z1 {
                        self.place_block(level, fill_block, x, y, z, chunk_bb);
                    } else {
                        self.place_block(level, edge_block, x, y, z, chunk_bb);
                    }
                }
            }
        }
    }
    /// `StructurePiece.maybeGenerateBlock`.
    #[allow(clippy::too_many_arguments)]
    fn maybe_generate_block(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        probability: f32,
        x: i32,
        y: i32,
        z: i32,
        block_state: BlockState,
    ) {
        if random.next_float() < probability {
            self.place_block(level, block_state, x, y, z, chunk_bb);
        }
    }
    /// `StructurePiece.generateUpperHalfSphere`.
    #[allow(clippy::too_many_arguments)]
    fn generate_upper_half_sphere(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        fill_block: BlockState,
        skip_air: bool,
    ) {
        let diag_x = (x1 - x0 + 1) as f32;
        let diag_y = (y1 - y0 + 1) as f32;
        let diag_z = (z1 - z0 + 1) as f32;
        let cx = x0 as f32 + diag_x / 2.0;
        let cz = z0 as f32 + diag_z / 2.0;
        for y in y0..=y1 {
            let normalized_y = (y - y0) as f32 / diag_y;
            for x in x0..=x1 {
                let normalized_x = (x as f32 - cx) / (diag_x * 0.5);
                for z in z0..=z1 {
                    let normalized_z = (z as f32 - cz) / (diag_z * 0.5);
                    if skip_air && self.get_block(level, x, y, z, chunk_bb).is_air() {
                        continue;
                    }
                    let dist = normalized_x * normalized_x
                        + normalized_y * normalized_y
                        + normalized_z * normalized_z;
                    if dist <= 1.05 {
                        self.place_block(level, fill_block, x, y, z, chunk_bb);
                    }
                }
            }
        }
    }
    /// `StructurePiece.fillColumnDown`.
    fn fill_column_down(
        &mut self,
        level: &mut dyn StructureLevel,
        block_state: BlockState,
        x: i32,
        start_y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) {
        fill_column_down(self.state(), level, block_state, x, start_y, z, chunk_bb);
    }
    /// `StructurePiece.createChest`.
    #[allow(clippy::too_many_arguments)]
    fn create_chest(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        x: i32,
        y: i32,
        z: i32,
        loot_table: &str,
    ) -> bool {
        let pos = self.world_pos(x, y, z);
        create_chest_at(self.state(), level, chunk_bb, random, pos, loot_table, None)
    }
    /// `StructurePiece.createChest(...BlockPos...)`.
    #[allow(clippy::too_many_arguments)]
    fn create_chest_at(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        pos: BlockPos,
        loot_table: &str,
        block_state: Option<BlockState>,
    ) -> bool {
        create_chest_at(self.state(), level, chunk_bb, random, pos, loot_table, block_state)
    }
    /// `StructurePiece.createDispenser`.
    #[allow(clippy::too_many_arguments)]
    fn create_dispenser(
        &mut self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        x: i32,
        y: i32,
        z: i32,
        facing: Direction,
        loot_table: &str,
    ) -> bool {
        create_dispenser(self.state(), level, chunk_bb, random, x, y, z, facing, loot_table)
    }
}

// ---------------------------------------------------------------------------
// Shared piece helpers (the `protected static`/`protected` methods of
// `StructurePiece` that operate on `(boundingBox, orientation, mirror,
// rotation, genDepth)`)
// ---------------------------------------------------------------------------

/// Piece state needed by the helpers below; structure piece implementations
/// hold one of these.
#[derive(Clone, Debug)]
pub struct PieceState {
    pub bounding_box: BoundingBox,
    pub orientation: Option<Direction>,
    pub mirror: Mirror,
    pub rotation: Rotation,
    pub gen_depth: i32,
}

impl PieceState {
    /// `StructurePiece(Type, genDepth, BoundingBox)`.
    pub fn new(gen_depth: i32, bounding_box: BoundingBox) -> Self {
        Self {
            bounding_box,
            orientation: None,
            mirror: Mirror::None,
            rotation: Rotation::None,
            gen_depth,
        }
    }

    pub fn with_orientation(mut self, orientation: Option<Direction>) -> Self {
        self.set_orientation(orientation);
        self
    }

    /// `StructurePiece.setOrientation`.
    pub fn set_orientation(&mut self, orientation: Option<Direction>) {
        self.orientation = orientation;
        match orientation {
            None => {
                self.rotation = Rotation::None;
                self.mirror = Mirror::None;
            }
            Some(Direction::South) => {
                self.mirror = Mirror::LeftRight;
                self.rotation = Rotation::None;
            }
            Some(Direction::West) => {
                self.mirror = Mirror::LeftRight;
                self.rotation = Rotation::Clockwise90;
            }
            Some(Direction::East) => {
                self.mirror = Mirror::None;
                self.rotation = Rotation::Clockwise90;
            }
            Some(_) => {
                self.mirror = Mirror::None;
                self.rotation = Rotation::None;
            }
        }
    }
}

/// `StructurePiece.makeBoundingBox`.
pub fn make_bounding_box(
    x: i32,
    y: i32,
    z: i32,
    direction: Direction,
    width: i32,
    height: i32,
    depth: i32,
) -> BoundingBox {
    if direction.axis() == Axis::Z {
        BoundingBox::new(x, y, z, x + width - 1, y + height - 1, z + depth - 1)
    } else {
        BoundingBox::new(x, y, z, x + depth - 1, y + height - 1, z + width - 1)
    }
}

/// `StructurePiece.getRandomHorizontalDirection`.
pub fn random_horizontal_direction(random: &mut mc_random::WorldgenRandom) -> Direction {
    Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize]
}

/// `StructurePiece.getWorldX`.
pub fn piece_world_x(state: &PieceState, x: i32, z: i32) -> i32 {
    match state.orientation {
        None => x,
        Some(Direction::North) | Some(Direction::South) => state.bounding_box.min_x + x,
        Some(Direction::West) => state.bounding_box.max_x - z,
        Some(Direction::East) => state.bounding_box.min_x + z,
        Some(_) => x,
    }
}

/// `StructurePiece.getWorldY`.
pub fn piece_world_y(state: &PieceState, y: i32) -> i32 {
    if state.orientation.is_none() {
        y
    } else {
        y + state.bounding_box.min_y
    }
}

/// `StructurePiece.getWorldZ`.
pub fn piece_world_z(state: &PieceState, x: i32, z: i32) -> i32 {
    match state.orientation {
        None => z,
        Some(Direction::North) => state.bounding_box.max_z - z,
        Some(Direction::South) => state.bounding_box.min_z + z,
        Some(Direction::West) | Some(Direction::East) => state.bounding_box.min_z + x,
        Some(_) => z,
    }
}

/// `StructurePiece.getWorldPos`.
pub fn piece_world_pos(state: &PieceState, x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(
        piece_world_x(state, x, z),
        piece_world_y(state, y),
        piece_world_z(state, x, z),
    )
}

/// `StructurePiece.getLocatorPosition`.
pub fn piece_locator_position(state: &PieceState) -> BlockPos {
    state.bounding_box.get_center()
}

/// `StructurePiece.isCloseToChunk`.
pub fn piece_is_close_to_chunk(state: &PieceState, pos: ChunkPos, distance: i32) -> bool {
    let cx = pos.x << 4;
    let cz = pos.z << 4;
    state
        .bounding_box
        .intersects_xz(cx - distance, cz - distance, cx + 15 + distance, cz + 15 + distance)
}

/// `StructurePiece.placeBlock`.
pub fn piece_place_block(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    block_state: BlockState,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) {
    place_block_impl(state, level, block_state, x, y, z, chunk_bb, |_, _, _, _| true)
}

/// `StructurePiece.placeBlock` with the `canBeReplaced` hook of the piece.
pub fn place_block_impl(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    block_state: BlockState,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
    can_be_replaced: impl Fn(&dyn StructureLevel, i32, i32, i32) -> bool,
) {
    let pos = piece_world_pos(state, x, y, z);
    if !chunk_bb.is_inside_pos(pos) {
        return;
    }
    if !can_be_replaced(level, x, y, z) {
        return;
    }
    let mut block_state = block_state;
    if state.mirror != Mirror::None {
        block_state = mirror_state(block_state, state.mirror);
    }
    if state.rotation != Rotation::None {
        block_state = rotate_state(block_state, state.rotation);
    }
    level.set_block_state(pos, block_state);
    if !level.fluid_state_is_empty(pos) {
        level.schedule_fluid_tick(pos);
    }
    if SHAPE_CHECK_BLOCKS
        .iter()
        .any(|b| *b == block_state.block().name())
    {
        level.mark_pos_for_postprocessing(pos);
    }
}

/// `StructurePiece.SHAPE_CHECK_BLOCKS`.
pub const SHAPE_CHECK_BLOCKS: &[&str] = &[
    "minecraft:nether_brick_fence",
    "minecraft:torch",
    "minecraft:wall_torch",
    "minecraft:oak_fence",
    "minecraft:spruce_fence",
    "minecraft:dark_oak_fence",
    "minecraft:pale_oak_fence",
    "minecraft:acacia_fence",
    "minecraft:birch_fence",
    "minecraft:jungle_fence",
    "minecraft:ladder",
    "minecraft:iron_bars",
];

/// `StructurePiece.getBlock`.
pub fn piece_get_block(
    state: &PieceState,
    level: &dyn StructureLevel,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) -> BlockState {
    let pos = piece_world_pos(state, x, y, z);
    if !chunk_bb.is_inside_pos(pos) {
        BlockState::AIR
    } else {
        level.block_state(pos)
    }
}

/// `StructurePiece.isInterior`.
pub fn piece_is_interior(
    state: &PieceState,
    level: &dyn StructureLevel,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) -> bool {
    let pos = piece_world_pos(state, x, y + 1, z);
    if !chunk_bb.is_inside_pos(pos) {
        crate::feature::trace::interior(pos, i32::MIN, false);
        return false;
    }
    let height = level.height(crate::structure::HeightmapType::OceanFloorWg, pos.x, pos.z);
    let result = pos.y < height;
    crate::feature::trace::interior(pos, height, result);
    result
}

/// `StructurePiece.generateAirBox`.
pub fn generate_air_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            for z in z0..=z1 {
                piece_place_block(state, level, BlockState::AIR, x, y, z, chunk_bb);
            }
        }
    }
}

/// `StructurePiece.generateBox(..., edge, fill, skipAir)`
#[allow(clippy::too_many_arguments)]
pub fn generate_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    edge_block: BlockState,
    fill_block: BlockState,
    skip_air: bool,
) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            for z in z0..=z1 {
                if skip_air && piece_get_block(state, level, x, y, z, chunk_bb).is_air() {
                    continue;
                }
                if y != y0 && y != y1 && x != x0 && x != x1 && z != z0 && z != z1 {
                    piece_place_block(state, level, fill_block, x, y, z, chunk_bb);
                } else {
                    piece_place_block(state, level, edge_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.generateBox(..., BlockSelector)`.
#[allow(clippy::too_many_arguments)]
pub fn generate_box_selector(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    skip_air: bool,
    random: &mut mc_random::WorldgenRandom,
    selector: &mut dyn BlockSelector,
) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            for z in z0..=z1 {
                if skip_air && piece_get_block(state, level, x, y, z, chunk_bb).is_air() {
                    continue;
                }
                selector.next(
                    random,
                    x,
                    y,
                    z,
                    y == y0 || y == y1 || x == x0 || x == x1 || z == z0 || z == z1,
                );
                let next = selector.get_next();
                piece_place_block(state, level, next, x, y, z, chunk_bb);
            }
        }
    }
}

/// `StructurePiece.generateMaybeBox`.
#[allow(clippy::too_many_arguments)]
pub fn generate_maybe_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut mc_random::WorldgenRandom,
    probability: f32,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    edge_block: BlockState,
    fill_block: BlockState,
    skip_air: bool,
    has_to_be_inside: bool,
) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            for z in z0..=z1 {
                if random.next_float() > probability {
                    continue;
                }
                if skip_air && piece_get_block(state, level, x, y, z, chunk_bb).is_air() {
                    continue;
                }
                if has_to_be_inside && !piece_is_interior(state, level, x, y, z, chunk_bb) {
                    continue;
                }
                if y != y0 && y != y1 && x != x0 && x != x1 && z != z0 && z != z1 {
                    piece_place_block(state, level, fill_block, x, y, z, chunk_bb);
                } else {
                    piece_place_block(state, level, edge_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.maybeGenerateBlock`.
#[allow(clippy::too_many_arguments)]
pub fn maybe_generate_block(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut mc_random::WorldgenRandom,
    probability: f32,
    x: i32,
    y: i32,
    z: i32,
    block_state: BlockState,
) {
    if random.next_float() < probability {
        piece_place_block(state, level, block_state, x, y, z, chunk_bb);
    }
}

/// `StructurePiece.generateUpperHalfSphere`.
#[allow(clippy::too_many_arguments)]
pub fn generate_upper_half_sphere(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    fill_block: BlockState,
    skip_air: bool,
) {
    let diag_x = (x1 - x0 + 1) as f32;
    let diag_y = (y1 - y0 + 1) as f32;
    let diag_z = (z1 - z0 + 1) as f32;
    let cx = x0 as f32 + diag_x / 2.0;
    let cz = z0 as f32 + diag_z / 2.0;
    for y in y0..=y1 {
        let normalized_y = (y - y0) as f32 / diag_y;
        for x in x0..=x1 {
            let normalized_x = (x as f32 - cx) / (diag_x * 0.5);
            for z in z0..=z1 {
                let normalized_z = (z as f32 - cz) / (diag_z * 0.5);
                if skip_air && piece_get_block(state, level, x, y, z, chunk_bb).is_air() {
                    continue;
                }
                let dist = normalized_x * normalized_x
                    + normalized_y * normalized_y
                    + normalized_z * normalized_z;
                if dist <= 1.05 {
                    piece_place_block(state, level, fill_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.fillColumnDown`.
pub fn fill_column_down(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    block_state: BlockState,
    x: i32,
    start_y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) {
    let mut pos = piece_world_pos(state, x, start_y, z);
    if !chunk_bb.is_inside_pos(pos) {
        return;
    }
    while is_replaceable_by_structures(level.block_state(pos)) && pos.y > level.min_y() + 1 {
        level.set_block_state(pos, block_state);
        pos = BlockPos::new(pos.x, pos.y - 1, pos.z);
    }
}

/// `Blocks.<name>` — registry lookup for the few blocks vanilla compares by
/// identity in `StructurePiece`.
pub(crate) fn block(name: &str) -> Block {
    Block::from_name(name).unwrap_or_else(|| panic!("unknown vanilla block {name}"))
}

/// `StructurePiece.isReplaceableByStructures`.
pub fn is_replaceable_by_structures(state: BlockState) -> bool {
    state.is_air()
        || state.physics().liquid
        || state.block() == block("minecraft:glow_lichen")
        || state.block() == block("minecraft:seagrass")
        || state.block() == block("minecraft:tall_seagrass")
}

/// `StructurePiece.createChest(WorldGenLevel,...)`
/// `createChest(ServerLevelAccessor, BoundingBox, RandomSource, BlockPos,
/// ResourceKey<LootTable>, BlockState)`.
///
/// The loot table id and seed are stored on the block entity
/// (`ChestBlockEntity.setLootTable`); resolution happens on first open,
/// server-side.
pub fn create_chest(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut mc_random::WorldgenRandom,
    x: i32,
    y: i32,
    z: i32,
    loot_table: &str,
) -> bool {
    let pos = piece_world_pos(state, x, y, z);
    create_chest_at(state, level, chunk_bb, random, pos, loot_table, None)
}

/// `StructurePiece.createChest(...BlockPos...)`.
pub fn create_chest_at(
    _state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut mc_random::WorldgenRandom,
    pos: BlockPos,
    loot_table: &str,
    block_state: Option<BlockState>,
) -> bool {
    if !chunk_bb.is_inside_pos(pos) || level.block_state(pos).block() == block("minecraft:chest") {
        return false;
    }
    let block_state =
        block_state.unwrap_or_else(|| reorient(level, pos, block("minecraft:chest").default_state()));
    level.set_block_state(pos, block_state);
    level.set_loot_block_entity(pos, loot_table, random.next_long());
    true
}

/// `StructurePiece.createDispenser`.
#[allow(clippy::too_many_arguments)]
pub fn create_dispenser(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut mc_random::WorldgenRandom,
    x: i32,
    y: i32,
    z: i32,
    facing: Direction,
    loot_table: &str,
) -> bool {
    let pos = piece_world_pos(state, x, y, z);
    if !chunk_bb.is_inside_pos(pos) || level.block_state(pos).block() == block("minecraft:dispenser") {
        return false;
    }
    let dispenser = block("minecraft:dispenser");
    let block_state = dispenser
        .default_state()
        .with_property("facing", facing.name())
        .unwrap_or(dispenser.default_state());
    piece_place_block(state, level, block_state, x, y, z, chunk_bb);
    level.set_loot_block_entity(pos, loot_table, random.next_long());
    true
}

/// `StructurePiece.reorient`.
pub fn reorient(level: &dyn StructureLevel, block_pos: BlockPos, block_state: BlockState) -> BlockState {
    let mut solid_neighbor: Option<Direction> = None;
    for direction in Direction::PLANE_HORIZONTAL {
        let relative = direction.relative(block_pos);
        let state = level.block_state(relative);
        if state.block() == block("minecraft:chest") {
            return block_state;
        }
        if state.physics().solid_render {
            if solid_neighbor.is_some() {
                solid_neighbor = None;
                break;
            }
            solid_neighbor = Some(direction);
        }
    }
    if let Some(dir) = solid_neighbor {
        return set_facing(block_state, dir.opposite());
    }
    let mut lock_dir = facing_of(block_state).unwrap_or(Direction::North);
    let mut relative = lock_dir.relative(block_pos);
    if level.block_state(relative).physics().solid_render {
        lock_dir = lock_dir.opposite();
        relative = lock_dir.relative(block_pos);
    }
    if level.block_state(relative).physics().solid_render {
        lock_dir = lock_dir.get_clockwise();
        relative = lock_dir.relative(block_pos);
    }
    if level.block_state(relative).physics().solid_render {
        lock_dir = lock_dir.opposite();
    }
    set_facing(block_state, lock_dir)
}

fn set_facing(state: BlockState, dir: Direction) -> BlockState {
    state.with_property("facing", dir.name()).unwrap_or(state)
}

fn facing_of(state: BlockState) -> Option<Direction> {
    state.property("facing").and_then(Direction::from_name)
}

/// `BaseSpawner.setEntityId` as structure pieces use
/// it: `getOrCreateNextSpawnData(...).getEntityToSpawn()
/// .putString("id", entityType)`.
///
/// On a freshly placed spawner the block entity's `SpawnPotentials` list is
/// empty, so `getOrCreateNextSpawnData` falls back
/// to a fresh `SpawnData` without consuming a random draw
/// (`WeightedList.getRandom` returns empty for an empty list). The chunk save
/// then writes `BaseSpawner.save`: `SpawnData:
/// {entity: {id: <type>}}`, an empty `SpawnPotentials` and the seven scalar
/// fields at their field-initializer values.
pub fn set_spawner_entity_id(
    level: &mut dyn StructureLevel,
    pos: BlockPos,
    entity_type: &str,
) {
    let Some(nbt) = level.block_entity_nbt_mut(pos) else {
        return;
    };
    write_spawner_entity_id(nbt, entity_type);
}

/// The nested-compound write shared by [`set_spawner_entity_id`] and
/// `MonsterRoomFeature`'s dungeon spawner:
/// both reach a `SpawnerBlockEntity`'s NBT, one through `StructureLevel`,
/// the other through `FeatureLevel`.
///
/// `setEntityId` mutates the live `BaseSpawner`, so every key `save` writes
/// lands on the stored compound: `SpawnData.entity.id`, `SpawnPotentials`
/// (empty for a fresh spawner) and the seven scalar fields. When they are
/// absent the scalars take the field initializers;
/// a spawner that already carries them keeps its values.
pub fn write_spawner_entity_id(nbt: &mut Compound, entity_type: &str) {
    for (key, default) in [
        ("Delay", 20i16),
        ("MinSpawnDelay", 200),
        ("MaxSpawnDelay", 800),
        ("SpawnCount", 4),
        ("MaxNearbyEntities", 6),
        ("RequiredPlayerRange", 16),
        ("SpawnRange", 4),
    ] {
        if !nbt.contains_key(key) {
            nbt.put_short(key, default);
        }
    }
    let spawn_data = match nbt.get_mut("SpawnData") {
        Some(mc_nbt::Tag::Compound(compound)) => compound,
        _ => {
            nbt.insert("SpawnData", mc_nbt::Tag::Compound(Compound::new()));
            match nbt.get_mut("SpawnData") {
                Some(mc_nbt::Tag::Compound(compound)) => compound,
                _ => unreachable!("just inserted a compound"),
            }
        }
    };
    let entity = match spawn_data.get_mut("entity") {
        Some(mc_nbt::Tag::Compound(compound)) => compound,
        _ => {
            spawn_data.insert("entity", mc_nbt::Tag::Compound(Compound::new()));
            match spawn_data.get_mut("entity") {
                Some(mc_nbt::Tag::Compound(compound)) => compound,
                _ => unreachable!("just inserted a compound"),
            }
        }
    };
    entity.insert("id", mc_nbt::Tag::String(entity_type.to_string()));
    if !nbt.contains_key("SpawnPotentials") {
        nbt.insert("SpawnPotentials", mc_nbt::Tag::List(mc_nbt::List::new()));
    }
    // `BlockEntity.saveWithoutMetadata` appends `components`; the
    // empty map is `{}` and the oracle's `/data get block` shows it on every structure spawner.
    if !nbt.contains_key("components") {
        nbt.insert("components", mc_nbt::Tag::Compound(Compound::new()));
    }
}

/// `StructurePiece.createBoundingBox`.
pub fn create_bounding_box<'a>(
    pieces: impl IntoIterator<Item = &'a BoundingBox>,
) -> BoundingBox {
    BoundingBox::encapsulating_boxes(pieces).expect("Unable to calculate boundingbox without pieces")
}

/// `StructurePiece.findCollisionPiece`.
pub fn find_collision_piece<'a>(
    boxes: impl IntoIterator<Item = &'a BoundingBox>,
    box_: &BoundingBox,
) -> Option<usize> {
    boxes
        .into_iter()
        .position(|b| b.intersects(box_))
}

#[cfg(test)]
mod rotation_table_tests {
    //! Exhaustive checks of `rotate_state` / `mirror_state` (the table behind
    //! `BlockStateBase.rotate/mirror`). Every
    //! expected value is written from the vanilla `rotate`/`mirror` body that
    //! the comment cites, for every state of each block in the family.
    use super::*;

    const CW_STEPS: [&str; 4] = ["north", "east", "south", "west"];

    fn states_of(name: &str) -> Vec<BlockState> {
        let block = Block::from_name(name).unwrap_or_else(|| panic!("unknown block {name}"));
        block
            .states()
            .map(|id| BlockState::from_id(id).expect("registry state id"))
            .collect()
    }

    fn describe(state: BlockState) -> String {
        format!("{}{:?}", state.block().name(), state.properties())
    }

    fn value(state: BlockState, key: &str) -> &'static str {
        state
            .property(key)
            .unwrap_or_else(|| panic!("{} has no {key}", describe(state)))
    }

    /// Every property outside `changed` must be identical after the transform.
    fn assert_others_unchanged(before: BlockState, after: BlockState, changed: &[&str]) {
        assert_eq!(after.block(), before.block(), "{}", describe(before));
        for (key, value) in &before.properties() {
            if changed.contains(key) {
                continue;
            }
            assert_eq!(after.property(key), Some(*value), "{} -> {}: {key}", describe(before), describe(after));
        }
    }

    /// `Rotation.rotate(Direction)`: horizontal directions
    /// turn clockwise, UP and DOWN stay.
    fn turn(dir: &'static str, rot: Rotation) -> &'static str {
        let Some(i) = CW_STEPS.iter().position(|d| *d == dir) else {
            return dir;
        };
        let steps = match rot {
            Rotation::None => 0,
            Rotation::Clockwise90 => 1,
            Rotation::Clockwise180 => 2,
            Rotation::CounterClockwise90 => 3,
        };
        CW_STEPS[(i + steps) % 4]
    }

    /// `Mirror.getRotation(Direction)`.
    fn mirror_rotation(mirror: Mirror, dir: &str) -> Rotation {
        match (mirror, dir) {
            (Mirror::LeftRight, "north" | "south") | (Mirror::FrontBack, "east" | "west") => Rotation::Clockwise180,
            _ => Rotation::None,
        }
    }

    // -- side booleans and wall sides ---------------------------------------

    /// Side properties in vanilla order `[north, east, south, west]`. The pale
    /// moss carpet names them `north_wall` etc..
    fn side_keys(state: BlockState) -> [&'static str; 4] {
        if state.property("north_wall").is_some() {
            ["north_wall", "east_wall", "south_wall", "west_wall"]
        } else {
            ["north", "east", "south", "west"]
        }
    }

    /// `CrossCollisionBlock.rotate`; the same
    /// permutation in `WallBlock.rotate`,
    /// `VineBlock.rotate`, `TripWireBlock.rotate`,
    /// `MossyCarpetBlock.rotate` and `HugeMushroomBlock.rotate`. The values
    /// `[N, E, S, W]` are permuted: CLOCKWISE_90 moves the west value to north.
    fn side_turn(v: [&'static str; 4], rot: Rotation) -> [&'static str; 4] {
        let [n, e, s, w] = v;
        match rot {
            Rotation::None => [n, e, s, w],
            Rotation::Clockwise90 => [w, n, e, s],
            Rotation::Clockwise180 => [s, w, n, e],
            Rotation::CounterClockwise90 => [e, s, w, n],
        }
    }

    /// `CrossCollisionBlock.mirror`: LEFT_RIGHT
    /// swaps north and south, FRONT_BACK swaps east and west.
    fn side_flip(v: [&'static str; 4], mirror: Mirror) -> [&'static str; 4] {
        let [n, e, s, w] = v;
        match mirror {
            Mirror::None => [n, e, s, w],
            Mirror::LeftRight => [s, e, n, w],
            Mirror::FrontBack => [n, w, s, e],
        }
    }

    /// Fences, panes, walls, vines, tripwire, mushroom blocks, multiface, the
    /// pale moss carpet, and redstone wire (`RedStoneWireBlock.rotate`). Glow lichen and sculk veins support
    /// all six faces, so `MultifaceBlock.canRotate`/`canMirrorX`/`canMirrorZ`
    /// are all true there.
    const SIDE_BLOCKS: &[&str] = &[
        "redstone_wire",
        "oak_fence",
        "nether_brick_fence",
        "iron_bars",
        "glass_pane",
        "blackstone_wall",
        "cobblestone_wall",
        "vine",
        "brown_mushroom_block",
        "tripwire",
        "pale_moss_carpet",
        "glow_lichen",
        "sculk_vein",
    ];

    #[test]
    fn side_properties_follow_vanilla_for_every_state() {
        for name in SIDE_BLOCKS {
            let states = states_of(name);
            assert!(!states.is_empty(), "{name} has no states");
            for state in states {
                let keys = side_keys(state);
                let sides = keys.map(|k| value(state, k));
                for rot in Rotation::ALL {
                    let out = rotate_state(state, rot);
                    assert_eq!(keys.map(|k| value(out, k)), side_turn(sides, rot), "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &keys);
                }
                for mirror in Mirror::ALL {
                    let out = mirror_state(state, mirror);
                    assert_eq!(keys.map(|k| value(out, k)), side_flip(sides, mirror), "mirror {mirror:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &keys);
                }
            }
        }
    }

    // -- rail shapes ---------------------------------------------------------

    /// `BaseRailBlock.rotate(RailShape, Rotation)`,
    /// one table per turn. A shape a table omits is unchanged.
    const RAIL_CW90: &[(&str, &str)] = &[
        ("ascending_east", "ascending_south"),
        ("ascending_west", "ascending_north"),
        ("ascending_north", "ascending_east"),
        ("ascending_south", "ascending_west"),
        ("north_south", "east_west"),
        ("east_west", "north_south"),
        ("south_east", "south_west"),
        ("south_west", "north_west"),
        ("north_west", "north_east"),
        ("north_east", "south_east"),
    ];
    const RAIL_CCW90: &[(&str, &str)] = &[
        ("ascending_east", "ascending_north"),
        ("ascending_west", "ascending_south"),
        ("ascending_north", "ascending_west"),
        ("ascending_south", "ascending_east"),
        ("north_south", "east_west"),
        ("east_west", "north_south"),
        ("south_east", "north_east"),
        ("south_west", "south_east"),
        ("north_west", "south_west"),
        ("north_east", "north_west"),
    ];
    const RAIL_CW180: &[(&str, &str)] = &[
        ("ascending_east", "ascending_west"),
        ("ascending_west", "ascending_east"),
        ("ascending_north", "ascending_south"),
        ("ascending_south", "ascending_north"),
        ("south_east", "north_west"),
        ("south_west", "north_east"),
        ("north_west", "south_east"),
        ("north_east", "south_west"),
    ];
    /// `BaseRailBlock.mirror(RailShape, Mirror)`:
    /// LEFT_RIGHT inverts Z (north/south), FRONT_BACK inverts X (east/west).
    const RAIL_LEFT_RIGHT: &[(&str, &str)] = &[
        ("ascending_north", "ascending_south"),
        ("ascending_south", "ascending_north"),
        ("south_east", "north_east"),
        ("south_west", "north_west"),
        ("north_west", "south_west"),
        ("north_east", "south_east"),
    ];
    const RAIL_FRONT_BACK: &[(&str, &str)] = &[
        ("ascending_east", "ascending_west"),
        ("ascending_west", "ascending_east"),
        ("south_east", "south_west"),
        ("south_west", "south_east"),
        ("north_west", "north_east"),
        ("north_east", "north_west"),
    ];

    fn rail_lookup(table: &[(&'static str, &'static str)], shape: &'static str) -> &'static str {
        table.iter().find(|(from, _)| *from == shape).map_or(shape, |(_, to)| *to)
    }

    #[test]
    fn rail_shapes_follow_vanilla_for_every_state() {
        for name in ["rail", "powered_rail", "detector_rail", "activator_rail"] {
            for state in states_of(name) {
                let shape = value(state, "shape");
                for rot in Rotation::ALL {
                    let out = rotate_state(state, rot);
                    let expect = match rot {
                        Rotation::None => shape,
                        Rotation::Clockwise90 => rail_lookup(RAIL_CW90, shape),
                        Rotation::CounterClockwise90 => rail_lookup(RAIL_CCW90, shape),
                        Rotation::Clockwise180 => rail_lookup(RAIL_CW180, shape),
                    };
                    assert_eq!(value(out, "shape"), expect, "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["shape"]);
                }
                for mirror in Mirror::ALL {
                    let out = mirror_state(state, mirror);
                    let expect = match mirror {
                        Mirror::None => shape,
                        Mirror::LeftRight => rail_lookup(RAIL_LEFT_RIGHT, shape),
                        Mirror::FrontBack => rail_lookup(RAIL_FRONT_BACK, shape),
                    };
                    assert_eq!(value(out, "shape"), expect, "mirror {mirror:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["shape"]);
                }
            }
        }
    }

    // -- stairs -------------------------------------------------------------

    /// `StairBlock.rotate` turns FACING and keeps SHAPE.
    /// `StairBlock.mirror` rotates the facing by CLOCKWISE_180 for every facing,
    /// then swaps the outer/inner shapes as its LEFT_RIGHT and FRONT_BACK
    /// switches do; STRAIGHT is kept.
    fn stairs_mirror_shape(shape: &'static str, mirror: Mirror) -> &'static str {
        match (mirror, shape) {
            (Mirror::LeftRight, "outer_left") => "outer_right",
            (Mirror::LeftRight, "outer_right") => "outer_left",
            (Mirror::LeftRight, "inner_left") => "inner_right",
            (Mirror::LeftRight, "inner_right") => "inner_left",
            (Mirror::FrontBack, "outer_left") => "outer_right",
            (Mirror::FrontBack, "outer_right") => "outer_left",
            _ => shape,
        }
    }

    #[test]
    fn stairs_follow_vanilla_for_every_state() {
        for name in ["oak_stairs", "purpur_stairs", "stone_stairs", "blackstone_stairs"] {
            for state in states_of(name) {
                let facing = value(state, "facing");
                let shape = value(state, "shape");
                for rot in Rotation::ALL {
                    let out = rotate_state(state, rot);
                    assert_eq!(value(out, "facing"), turn(facing, rot), "rotate {rot:?}: {}", describe(state));
                    assert_eq!(value(out, "shape"), shape, "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["facing"]);
                }
                for mirror in Mirror::ALL {
                    let out = mirror_state(state, mirror);
                    // `StairBlock.mirror` turns the stair only when its facing is on the mirror's
                    // axis (195); otherwise it is the identity.
                    let on_axis = match mirror {
                        Mirror::None => false,
                        Mirror::LeftRight => matches!(facing, "north" | "south"),
                        Mirror::FrontBack => matches!(facing, "east" | "west"),
                    };
                    let (expect_facing, expect_shape) = if on_axis {
                        (turn(facing, Rotation::Clockwise180), stairs_mirror_shape(shape, mirror))
                    } else {
                        (facing, shape)
                    };
                    assert_eq!(value(out, "facing"), expect_facing, "mirror {mirror:?}: {}", describe(state));
                    assert_eq!(value(out, "shape"), expect_shape, "mirror {mirror:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["facing", "shape"]);
                }
            }
        }
    }

    // -- doors ---------------------------------------------------------------

    /// `DoorBlock.mirror`: for any mirror but NONE,
    /// `state.rotate(mirror.getRotation(facing)).cycle(HINGE)`. The hinge flips
    /// for FRONT_BACK as well as LEFT_RIGHT.
    #[test]
    fn doors_follow_vanilla_for_every_state() {
        for state in states_of("oak_door") {
            let facing = value(state, "facing");
            let hinge = value(state, "hinge");
            for rot in Rotation::ALL {
                let out = rotate_state(state, rot);
                assert_eq!(value(out, "facing"), turn(facing, rot), "rotate {rot:?}: {}", describe(state));
                assert_others_unchanged(state, out, &["facing"]);
            }
            for mirror in Mirror::ALL {
                let out = mirror_state(state, mirror);
                let (expect_facing, expect_hinge) = match mirror {
                    Mirror::None => (facing, hinge),
                    _ => (
                        turn(facing, mirror_rotation(mirror, facing)),
                        if hinge == "left" { "right" } else { "left" },
                    ),
                };
                assert_eq!(value(out, "facing"), expect_facing, "mirror {mirror:?}: {}", describe(state));
                assert_eq!(value(out, "hinge"), expect_hinge, "mirror {mirror:?}: {}", describe(state));
                assert_others_unchanged(state, out, &["facing", "hinge"]);
            }
        }
    }

    // -- facing ------------------------------------------------------------

    /// Facing overrides that mirror as `state.rotate(mirror.getRotation(facing))`
    /// (`HorizontalDirectionalBlock.mirror`, `DispenserBlock.mirror`,
    /// `ObserverBlock.mirror`, `PistonBaseBlock.mirror`, `HopperBlock.mirror`,
    /// `LecternBlock.mirror`, `ChestBlock.mirror`, `AbstractFurnaceBlock.mirror`,
    /// `StonecutterBlock.mirror`, `WallTorchBlock.mirror`, `TrapDoorBlock`)
    /// and `RodBlock.mirror` (`mirror.mirror(facing)`, the same result).
    const FACING_ROTATE_AND_MIRROR: &[&str] = &[
        "furnace",
        "dispenser",
        "observer",
        "piston",
        "hopper",
        "lectern",
        "chest",
        "stonecutter",
        "wall_torch",
        "oak_fence_gate",
        "oak_trapdoor",
        "end_rod",
    ];
    /// `AnvilBlock` overrides only `rotate`; `mirror` is the
    /// identity from `BlockBehaviour.mirror`.
    const FACING_ROTATE_ONLY: &[&str] = &["anvil", "chipped_anvil", "damaged_anvil"];

    #[test]
    fn facing_blocks_follow_vanilla_for_every_state() {
        for name in FACING_ROTATE_AND_MIRROR.iter().chain(FACING_ROTATE_ONLY) {
            let rotate_only = FACING_ROTATE_ONLY.contains(name);
            for state in states_of(name) {
                let facing = value(state, "facing");
                for rot in Rotation::ALL {
                    let out = rotate_state(state, rot);
                    assert_eq!(value(out, "facing"), turn(facing, rot), "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["facing"]);
                }
                for mirror in Mirror::ALL {
                    let out = mirror_state(state, mirror);
                    let expect = match (mirror, rotate_only) {
                        (Mirror::None, _) | (_, true) => facing,
                        _ => turn(facing, mirror_rotation(mirror, facing)),
                    };
                    assert_eq!(value(out, "facing"), expect, "mirror {mirror:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["facing"]);
                }
            }
        }
    }

    /// Blocks whose class chain declares neither `rotate` nor `mirror` (their
    /// classes extend `Block` directly, or `PipeBlock`, `BaseFireBlock` and
    /// `SpeleothemBlock`). `BlockBehaviour` returns the state unchanged for both
    /// so these states must not turn even though
    /// they carry side or facing properties.
    #[test]
    fn blocks_without_vanilla_override_are_identity() {
        for name in ["chorus_plant", "fire", "pointed_dripstone", "sulfur_spike"] {
            for state in states_of(name) {
                for rot in Rotation::ALL {
                    assert_eq!(rotate_state(state, rot), state, "rotate {rot:?}: {}", describe(state));
                }
                for mirror in Mirror::ALL {
                    assert_eq!(mirror_state(state, mirror), state, "mirror {mirror:?}: {}", describe(state));
                }
            }
        }
    }

    // -- axis and rotation16 ------------------------------------------------

    /// `RotatedPillarBlock.rotatePillar`: the
    /// 90° turns swap X and Z, 180° keeps the axis. Only `rotate` is overridden,
    /// so mirror is the identity.
    #[test]
    fn axis_blocks_follow_vanilla_for_every_state() {
        for name in ["oak_log", "iron_chain", "nether_portal", "creaking_heart"] {
            for state in states_of(name) {
                let axis = value(state, "axis");
                for rot in Rotation::ALL {
                    let out = rotate_state(state, rot);
                    let expect = match (rot, axis) {
                        (Rotation::Clockwise90 | Rotation::CounterClockwise90, "x") => "z",
                        (Rotation::Clockwise90 | Rotation::CounterClockwise90, "z") => "x",
                        _ => axis,
                    };
                    assert_eq!(value(out, "axis"), expect, "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["axis"]);
                }
                for mirror in Mirror::ALL {
                    assert_eq!(mirror_state(state, mirror), state, "mirror {mirror:?}: {}", describe(state));
                }
            }
        }
    }

    /// `BannerBlock`, `StandingSignBlock`, `CeilingHangingSignBlock` and
    /// `SkullBlock` use `Rotation.rotate(int, 16)` and `Mirror.mirror(int, 16)`
    #[test]
    fn rotation16_blocks_follow_vanilla_for_every_state() {
        for name in ["white_banner", "oak_sign", "skeleton_skull"] {
            for state in states_of(name) {
                let v: i32 = value(state, "rotation").parse().expect("rotation");
                for rot in Rotation::ALL {
                    let steps = match rot {
                        Rotation::None => 0,
                        Rotation::Clockwise90 => 4,
                        Rotation::Clockwise180 => 8,
                        Rotation::CounterClockwise90 => 12,
                    };
                    let expect = (v + steps) % 16;
                    let out = rotate_state(state, rot);
                    assert_eq!(value(out, "rotation"), expect.to_string(), "rotate {rot:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["rotation"]);
                }
                for mirror in Mirror::ALL {
                    let half = 8;
                    let corrected = if v > half { v - 16 } else { v };
                    let expect = match mirror {
                        Mirror::None => v,
                        Mirror::LeftRight => (half - corrected + 16) % 16,
                        Mirror::FrontBack => (16 - corrected) % 16,
                    };
                    let out = mirror_state(state, mirror);
                    assert_eq!(value(out, "rotation"), expect.to_string(), "mirror {mirror:?}: {}", describe(state));
                    assert_others_unchanged(state, out, &["rotation"]);
                }
            }
        }
    }
}

#[cfg(test)]
mod spawner_write_tests {
    //! `write_spawner_entity_id` writes the compound `BaseSpawner.save`
    //!  produces for a fresh `SpawnerBlockEntity`
    //! whose `setEntityId` ran: the seven scalar fields at their field
    //! initializers, `SpawnData.entity.id` and an
    //! empty `SpawnPotentials`.
    use super::*;

    fn short(nbt: &Compound, key: &str) -> i16 {
        match nbt.get(key) {
            Some(mc_nbt::Tag::Short(v)) => *v,
            other => panic!("{key}: expected a short, got {other:?}"),
        }
    }

    #[test]
    fn a_fresh_spawner_saves_the_full_base_spawner_shape() {
        let mut nbt = Compound::new();
        nbt.put_str("id", "minecraft:mob_spawner");
        nbt.put_int("x", 1);
        nbt.put_int("y", 2);
        nbt.put_int("z", 3);
        write_spawner_entity_id(&mut nbt, "minecraft:blaze");
        for (key, default) in [
            ("Delay", 20i16),
            ("MinSpawnDelay", 200),
            ("MaxSpawnDelay", 800),
            ("SpawnCount", 4),
            ("MaxNearbyEntities", 6),
            ("RequiredPlayerRange", 16),
            ("SpawnRange", 4),
        ] {
            assert_eq!(short(&nbt, key), default, "{key}");
        }
        match nbt.get("SpawnData") {
            Some(mc_nbt::Tag::Compound(sd)) => match sd.get("entity") {
                Some(mc_nbt::Tag::Compound(e)) => {
                    assert_eq!(e.get_str("id"), Some("minecraft:blaze"));
                }
                other => panic!("SpawnData.entity: expected a compound, got {other:?}"),
            },
            other => panic!("SpawnData: expected a compound, got {other:?}"),
        }
        assert_eq!(nbt.get_list("SpawnPotentials").map(|l| l.len()), Some(0), "empty WeightedList");
        assert!(matches!(nbt.get("components"), Some(mc_nbt::Tag::Compound(c)) if c.is_empty()), "BlockEntity");
        // The scaffold (`id`/`x`/`y`/`z`) is `saveWithId`'s,
        // not `BaseSpawner.save`'s — the helper leaves it alone.
        assert_eq!(nbt.get_str("id"), Some("minecraft:mob_spawner"));
    }

    /// An already-loaded spawner keeps the scalar values its compound carries:
    /// `setEntityId` touches only `nextSpawnData`.
    #[test]
    fn existing_spawner_values_are_preserved() {
        let mut nbt = Compound::new();
        nbt.put_short("Delay", 7);
        nbt.put_short("SpawnRange", 2);
        write_spawner_entity_id(&mut nbt, "minecraft:silverfish");
        assert_eq!(short(&nbt, "Delay"), 7);
        assert_eq!(short(&nbt, "SpawnRange"), 2);
        assert_eq!(short(&nbt, "MinSpawnDelay"), 200, "absent keys take the field initializer");
    }
}
