//! `WoodlandMansionStructure`
//! (81 lines) and `WoodlandMansionPieces` (1306 lines): the woodland
//! mansion. `MansionGrid` carves an 11x11 room layout (recursive corridors,
//! room identification with door flags, then the optional third floor), and
//! `MansionPiecePlacer` walks that grid into the template pieces of all three
//! floors. `afterPlace` backfills the ground under the finished mansion.
//!
//! RNG order is the contract here: `MansionGrid` consumes the context random
//! first (shuffles, door rolls, recursive corridor walks), then the placer's
//! room templates draw in the exact branch order of
//! `addRoom1x1`/`addRoom1x2`/`addRoom2x2`.
//!
//! Templates come from the embedded asset blob as
//! `minecraft:woodland_mansion/<name>`; every piece places through the shared
//! `TemplateStructurePiece` support in `shared_template.rs`
//! (`TemplateStructurePiece`).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::finalize_spawn::finalize_structure_entity;
use crate::structure::piece::{
    block, create_chest_at, Direction, Mirror, PieceState, Rotation, StructurePiece,
};
use crate::structure::processor::{BlockIgnoreProcessor, Processor};
use crate::structure::structures::igloo::shared_template::{
    offset, template_bounding_box, TemplatePieceBase,
};
use crate::structure::template::{
    StructurePlaceSettings, StructureTemplate, StructureTemplateManager,
};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, PiecesContainer, StructureBehavior,
    StructureLevel,
};

/// `MansionGrid.DEFAULT_SIZE` (`WoodlandMansionPieces`).
const DEFAULT_SIZE: i32 = 11;
/// `MansionGrid.CLEAR` (`WoodlandMansionPieces`).
const CLEAR: i32 = 0;
/// `MansionGrid.CORRIDOR` (`WoodlandMansionPieces`).
const CORRIDOR: i32 = 1;
/// `MansionGrid.ROOM` (`WoodlandMansionPieces`).
const ROOM: i32 = 2;
/// `MansionGrid.START_ROOM` (`WoodlandMansionPieces`).
const START_ROOM: i32 = 3;
/// `MansionGrid.TEST_ROOM` (`WoodlandMansionPieces`).
const TEST_ROOM: i32 = 4;
/// `MansionGrid.BLOCKED` (`WoodlandMansionPieces`).
const BLOCKED: i32 = 5;
/// `MansionGrid.ROOM_1x1` (`WoodlandMansionPieces`).
const ROOM_1X1: i32 = 65536;
/// `MansionGrid.ROOM_1x2` (`WoodlandMansionPieces`).
const ROOM_1X2: i32 = 131072;
/// `MansionGrid.ROOM_2x2` (`WoodlandMansionPieces`).
const ROOM_2X2: i32 = 262144;
/// `MansionGrid.ROOM_ORIGIN_FLAG` (`WoodlandMansionPieces`).
const ROOM_ORIGIN_FLAG: i32 = 1048576;
/// `MansionGrid.ROOM_DOOR_FLAG` (`WoodlandMansionPieces`).
const ROOM_DOOR_FLAG: i32 = 2097152;
/// `MansionGrid.ROOM_STAIRS_FLAG` (`WoodlandMansionPieces`).
const ROOM_STAIRS_FLAG: i32 = 4194304;
/// `MansionGrid.ROOM_CORRIDOR_FLAG` (`WoodlandMansionPieces`).
const ROOM_CORRIDOR_FLAG: i32 = 8388608;
/// `MansionGrid.ROOM_TYPE_MASK` (`WoodlandMansionPieces`).
const ROOM_TYPE_MASK: i32 = 983040;
/// `MansionGrid.ROOM_ID_MASK` (`WoodlandMansionPieces`).
const ROOM_ID_MASK: i32 = 65535;

// ---------------------------------------------------------------------------
// Block position helpers (mc_data's BlockPos has only `new`)
// ---------------------------------------------------------------------------

/// `Direction.getStepX` (`Direction`).
fn step_x(direction: Direction) -> i32 {
    direction.step().0
}

/// `Direction.getStepZ` (`Direction`).
fn step_z(direction: Direction) -> i32 {
    direction.step().2
}

/// `BlockPos.above(int)` (`BlockPos`) — `BlockPos.offset(0, n, 0)`.
fn above(pos: BlockPos, distance: i32) -> BlockPos {
    offset(pos, 0, distance, 0)
}

/// `BlockPos.relative(Direction, int)` (`BlockPos`).
fn relative(pos: BlockPos, direction: Direction, steps: i32) -> BlockPos {
    offset(
        pos,
        step_x(direction) * steps,
        0,
        step_z(direction) * steps,
    )
}

/// `BlockPos.rotate(Rotation)` (`BlockPos`).
fn pos_rotate(pos: BlockPos, rotation: Rotation) -> BlockPos {
    match rotation {
        Rotation::Clockwise90 => BlockPos::new(-pos.z, pos.y, pos.x),
        Rotation::Clockwise180 => BlockPos::new(-pos.x, pos.y, -pos.z),
        Rotation::CounterClockwise90 => BlockPos::new(pos.z, pos.y, -pos.x),
        Rotation::None => pos,
    }
}

/// `RandomSource.nextBoolean()` (`BitRandomSource`) for the
/// generation `WorldgenRandom`, which does not expose the legacy `nextBoolean`
/// convenience (`WorldgenRandom extends BitRandomSource` in vanilla, so the
/// same `next(1) != 0` draw; mineshaft/nether fortress keep the same helper).
fn next_boolean(random: &mut WorldgenRandom) -> bool {
    random.next(1) != 0
}

/// `Util.shuffle` (`Util`): one `nextInt(i)` per step, swapping
/// `i - 1` with the drawn index.
fn shuffle(list: &mut [(i32, i32)], random: &mut WorldgenRandom) {
    for i in (2..=list.len() as i32).rev() {
        let swap_to = random.next_int_bound(i);
        list.swap(swap_to as usize, (i - 1) as usize);
    }
}

// ---------------------------------------------------------------------------
// SimpleGrid
// ---------------------------------------------------------------------------

/// `SimpleGrid` (`WoodlandMansionPieces`): `int[width][height]`
/// with a value for out-of-bounds reads (and ignored out-of-bounds writes).
struct SimpleGrid {
    grid: Vec<i32>,
    width: i32,
    height: i32,
    value_if_outside: i32,
}

impl SimpleGrid {
    /// `SimpleGrid(int, int, int)` (`WoodlandMansionPieces`).
    fn new(width: i32, height: i32, value_if_outside: i32) -> Self {
        Self {
            grid: vec![0; (width * height) as usize],
            width,
            height,
            value_if_outside,
        }
    }

    /// `SimpleGrid.set(x, y, value)` (`WoodlandMansionPieces`).
    fn set(&mut self, x: i32, y: i32, value: i32) {
        if x >= 0 && x < self.width && y >= 0 && y < self.height {
            self.grid[(x * self.height + y) as usize] = value;
        }
    }

    /// `SimpleGrid.set(x0, y0, x1, y1, value)`
    /// (`WoodlandMansionPieces`).
    fn set_range(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, value: i32) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.set(x, y, value);
            }
        }
    }

    /// `SimpleGrid.get(x, y)` (`WoodlandMansionPieces`).
    fn get(&self, x: i32, y: i32) -> i32 {
        if x >= 0 && x < self.width && y >= 0 && y < self.height {
            self.grid[(x * self.height + y) as usize]
        } else {
            self.value_if_outside
        }
    }

    /// `SimpleGrid.setif(x, y, ifValue, value)` (`WoodlandMansionPieces`).
    fn set_if(&mut self, x: i32, y: i32, if_value: i32, value: i32) {
        if self.get(x, y) == if_value {
            self.set(x, y, value);
        }
    }

    /// `SimpleGrid.edgesTo(x, y, ifValue)` (`WoodlandMansionPieces`).
    fn edges_to(&self, x: i32, y: i32, if_value: i32) -> bool {
        self.get(x - 1, y) == if_value
            || self.get(x + 1, y) == if_value
            || self.get(x, y + 1) == if_value
            || self.get(x, y - 1) == if_value
    }
}

// ---------------------------------------------------------------------------
// MansionGrid
// ---------------------------------------------------------------------------

/// `MansionGrid.isHouse` (`WoodlandMansionPieces`).
fn is_house(grid: &SimpleGrid, x: i32, y: i32) -> bool {
    let value = grid.get(x, y);
    value == CORRIDOR || value == ROOM || value == START_ROOM || value == TEST_ROOM
}

/// `MansionGrid.recursiveCorridor` (`WoodlandMansionPieces`): walk
/// a corridor in `heading` direction for `depth` steps, at each step trying up
/// to eight random turns (draw order per attempt: `nextInt(4)`, then
/// `nextBoolean()` only for EAST candidates).
fn recursive_corridor(
    grid: &mut SimpleGrid,
    random: &mut WorldgenRandom,
    x: i32,
    y: i32,
    heading: Direction,
    depth: i32,
) {
    if depth <= 0 {
        return;
    }
    grid.set(x, y, CORRIDOR);
    grid.set_if(x + step_x(heading), y + step_z(heading), CLEAR, CORRIDOR);

    for _ in 0..8 {
        let next_dir = Direction::from_2d_data_value(random.next_int_bound(4));
        if next_dir != heading.opposite()
            && (next_dir != Direction::East || !next_boolean(random))
        {
            let nx = x + step_x(heading);
            let ny = y + step_z(heading);
            if grid.get(nx + step_x(next_dir), ny + step_z(next_dir)) == CLEAR
                && grid.get(nx + step_x(next_dir) * 2, ny + step_z(next_dir) * 2) == CLEAR
            {
                recursive_corridor(
                    grid,
                    random,
                    x + step_x(heading) + step_x(next_dir),
                    y + step_z(heading) + step_z(next_dir),
                    next_dir,
                    depth - 1,
                );
                break;
            }
        }
    }

    let cw = heading.get_clockwise();
    let ccw = heading.get_counter_clockwise();
    grid.set_if(x + step_x(cw), y + step_z(cw), CLEAR, ROOM);
    grid.set_if(x + step_x(ccw), y + step_z(ccw), CLEAR, ROOM);
    grid.set_if(
        x + step_x(heading) + step_x(cw),
        y + step_z(heading) + step_z(cw),
        CLEAR,
        ROOM,
    );
    grid.set_if(
        x + step_x(heading) + step_x(ccw),
        y + step_z(heading) + step_z(ccw),
        CLEAR,
        ROOM,
    );
    grid.set_if(x + step_x(heading) * 2, y + step_z(heading) * 2, CLEAR, ROOM);
    grid.set_if(x + step_x(cw) * 2, y + step_z(cw) * 2, CLEAR, ROOM);
    grid.set_if(x + step_x(ccw) * 2, y + step_z(ccw) * 2, CLEAR, ROOM);
}

/// `MansionGrid.cleanEdges` (`WoodlandMansionPieces`): promote
/// clear cells that touch the layout to rooms. Reads the grid as it is being
/// rewritten (y-major, x-minor), exactly like vanilla.
fn clean_edges(grid: &mut SimpleGrid) -> bool {
    let mut touched = false;

    for y in 0..grid.height {
        for x in 0..grid.width {
            if grid.get(x, y) == CLEAR {
                let mut direct_neighbors = 0;
                direct_neighbors += i32::from(is_house(grid, x + 1, y));
                direct_neighbors += i32::from(is_house(grid, x - 1, y));
                direct_neighbors += i32::from(is_house(grid, x, y + 1));
                direct_neighbors += i32::from(is_house(grid, x, y - 1));
                if direct_neighbors >= 3 {
                    grid.set(x, y, ROOM);
                    touched = true;
                } else if direct_neighbors == 2 {
                    let mut diagonal_neighbors = 0;
                    diagonal_neighbors += i32::from(is_house(grid, x + 1, y + 1));
                    diagonal_neighbors += i32::from(is_house(grid, x - 1, y + 1));
                    diagonal_neighbors += i32::from(is_house(grid, x + 1, y - 1));
                    diagonal_neighbors += i32::from(is_house(grid, x - 1, y - 1));
                    if diagonal_neighbors <= 1 {
                        grid.set(x, y, ROOM);
                        touched = true;
                    }
                }
            }
        }
    }

    touched
}

/// `MansionGrid.identifyRooms` (`WoodlandMansionPieces`): shuffle
/// the room candidates, then grow each untouched one into a 1x1/1x2/2x2 room
/// with its door cell flagged. Per-room draws: two `nextBoolean()`s for the
/// door corner (after the shuffle draws `nextInt(i)` per swap).
fn identify_rooms(from_grid: &SimpleGrid, room_grid: &mut SimpleGrid, random: &mut WorldgenRandom) {
    let mut room_pos: Vec<(i32, i32)> = Vec::new();

    for y in 0..from_grid.height {
        for x in 0..from_grid.width {
            if from_grid.get(x, y) == ROOM {
                room_pos.push((x, y));
            }
        }
    }

    shuffle(&mut room_pos, random);
    let mut room_id = 10;

    for (x, y) in room_pos {
        if room_grid.get(x, y) != 0 {
            continue;
        }
        let mut x0 = x;
        let mut x1 = x;
        let mut y0 = y;
        let mut y1 = y;
        let mut room_type = ROOM_1X1;
        if room_grid.get(x + 1, y) == 0
            && room_grid.get(x, y + 1) == 0
            && room_grid.get(x + 1, y + 1) == 0
            && from_grid.get(x + 1, y) == ROOM
            && from_grid.get(x, y + 1) == ROOM
            && from_grid.get(x + 1, y + 1) == ROOM
        {
            x1 += 1;
            y1 += 1;
            room_type = ROOM_2X2;
        } else if room_grid.get(x - 1, y) == 0
            && room_grid.get(x, y + 1) == 0
            && room_grid.get(x - 1, y + 1) == 0
            && from_grid.get(x - 1, y) == ROOM
            && from_grid.get(x, y + 1) == ROOM
            && from_grid.get(x - 1, y + 1) == ROOM
        {
            x0 -= 1;
            y1 += 1;
            room_type = ROOM_2X2;
        } else if room_grid.get(x - 1, y) == 0
            && room_grid.get(x, y - 1) == 0
            && room_grid.get(x - 1, y - 1) == 0
            && from_grid.get(x - 1, y) == ROOM
            && from_grid.get(x, y - 1) == ROOM
            && from_grid.get(x - 1, y - 1) == ROOM
        {
            x0 -= 1;
            y0 -= 1;
            room_type = ROOM_2X2;
        } else if room_grid.get(x + 1, y) == 0 && from_grid.get(x + 1, y) == ROOM {
            x1 += 1;
            room_type = ROOM_1X2;
        } else if room_grid.get(x, y + 1) == 0 && from_grid.get(x, y + 1) == ROOM {
            y1 += 1;
            room_type = ROOM_1X2;
        } else if room_grid.get(x - 1, y) == 0 && from_grid.get(x - 1, y) == ROOM {
            x0 -= 1;
            room_type = ROOM_1X2;
        } else if room_grid.get(x, y - 1) == 0 && from_grid.get(x, y - 1) == ROOM {
            y0 -= 1;
            room_type = ROOM_1X2;
        }

        let mut door_x = if next_boolean(random) { x0 } else { x1 };
        let mut door_y = if next_boolean(random) { y0 } else { y1 };
        let mut door_flag = ROOM_DOOR_FLAG;
        if !from_grid.edges_to(door_x, door_y, CORRIDOR) {
            door_x = if door_x == x0 { x1 } else { x0 };
            door_y = if door_y == y0 { y1 } else { y0 };
            if !from_grid.edges_to(door_x, door_y, CORRIDOR) {
                door_y = if door_y == y0 { y1 } else { y0 };
                if !from_grid.edges_to(door_x, door_y, CORRIDOR) {
                    door_x = if door_x == x0 { x1 } else { x0 };
                    door_y = if door_y == y0 { y1 } else { y0 };
                    if !from_grid.edges_to(door_x, door_y, CORRIDOR) {
                        door_flag = 0;
                        door_x = x0;
                        door_y = y0;
                    }
                }
            }
        }

        for ry in y0..=y1 {
            for rx in x0..=x1 {
                if rx == door_x && ry == door_y {
                    room_grid.set(rx, ry, ROOM_ORIGIN_FLAG | door_flag | room_type | room_id);
                } else {
                    room_grid.set(rx, ry, room_type | room_id);
                }
            }
        }
        room_id += 1;
    }
}

/// `MansionGrid` (`WoodlandMansionPieces`): the 11x11 layout of
/// the ground/second floor plus the third-floor grid and the per-floor room
/// metadata grids.
struct MansionGrid {
    base_grid: SimpleGrid,
    third_floor_grid: SimpleGrid,
    floor_rooms: [SimpleGrid; 3],
    entrance_x: i32,
    entrance_y: i32,
}

impl MansionGrid {
    /// `MansionGrid(RandomSource)` (`WoodlandMansionPieces`).
    fn new(random: &mut WorldgenRandom) -> Self {
        let entrance_x = 7;
        let entrance_y = 4;
        let mut base_grid = SimpleGrid::new(DEFAULT_SIZE, DEFAULT_SIZE, BLOCKED);
        // `WoodlandMansionPieces`: the entrance stamp.
        base_grid.set_range(
            entrance_x,
            entrance_y,
            entrance_x + 1,
            entrance_y + 1,
            START_ROOM,
        );
        base_grid.set_range(entrance_x - 1, entrance_y, entrance_x - 1, entrance_y + 1, ROOM);
        base_grid.set_range(
            entrance_x + 2,
            entrance_y - 2,
            entrance_x + 3,
            entrance_y + 3,
            BLOCKED,
        );
        base_grid.set_range(
            entrance_x + 1,
            entrance_y - 2,
            entrance_x + 1,
            entrance_y - 1,
            CORRIDOR,
        );
        base_grid.set_range(
            entrance_x + 1,
            entrance_y + 2,
            entrance_x + 1,
            entrance_y + 3,
            CORRIDOR,
        );
        base_grid.set(entrance_x - 1, entrance_y - 1, CORRIDOR);
        base_grid.set(entrance_x - 1, entrance_y + 2, CORRIDOR);
        base_grid.set_range(0, 0, 11, 1, BLOCKED);
        base_grid.set_range(0, 9, 11, 11, BLOCKED);
        recursive_corridor(&mut base_grid, random, entrance_x, entrance_y - 2, Direction::West, 6);
        recursive_corridor(&mut base_grid, random, entrance_x, entrance_y + 3, Direction::West, 6);
        recursive_corridor(&mut base_grid, random, entrance_x - 2, entrance_y - 1, Direction::West, 3);
        recursive_corridor(&mut base_grid, random, entrance_x - 2, entrance_y + 2, Direction::West, 3);

        while clean_edges(&mut base_grid) {}

        let mut floor_rooms = [
            SimpleGrid::new(DEFAULT_SIZE, DEFAULT_SIZE, BLOCKED),
            SimpleGrid::new(DEFAULT_SIZE, DEFAULT_SIZE, BLOCKED),
            SimpleGrid::new(DEFAULT_SIZE, DEFAULT_SIZE, BLOCKED),
        ];
        identify_rooms(&base_grid, &mut floor_rooms[0], random);
        identify_rooms(&base_grid, &mut floor_rooms[1], random);
        floor_rooms[0].set_range(
            entrance_x + 1,
            entrance_y,
            entrance_x + 1,
            entrance_y + 1,
            ROOM_CORRIDOR_FLAG,
        );
        floor_rooms[1].set_range(
            entrance_x + 1,
            entrance_y,
            entrance_x + 1,
            entrance_y + 1,
            ROOM_CORRIDOR_FLAG,
        );

        let mut grid = Self {
            base_grid,
            // `new SimpleGrid(this.baseGrid.width, this.baseGrid.height, 5)`
            // (`WoodlandMansionPieces`).
            third_floor_grid: SimpleGrid::new(DEFAULT_SIZE, DEFAULT_SIZE, BLOCKED),
            floor_rooms,
            entrance_x,
            entrance_y,
        };
        grid.setup_third_floor(random);
        identify_rooms(&grid.third_floor_grid, &mut grid.floor_rooms[2], random);
        grid
    }

    /// `MansionGrid.isRoomId` (`WoodlandMansionPieces`): the grid
    /// argument exists for symmetry with vanilla; the lookup only reads
    /// `floorRooms[floor]`.
    fn is_room_id(&self, _grid: &SimpleGrid, x: i32, y: i32, floor: usize, room_id: i32) -> bool {
        self.floor_rooms[floor].get(x, y) & ROOM_ID_MASK == room_id
    }

    /// `MansionGrid.get1x2RoomDirection` (`WoodlandMansionPieces`):
    /// the first horizontal neighbour with the same room id (HORIZONTAL order
    /// is NORTH, EAST, SOUTH, WEST).
    fn get_1x2_room_direction(
        &self,
        grid: &SimpleGrid,
        x: i32,
        y: i32,
        floor_num: usize,
        room_id: i32,
    ) -> Option<Direction> {
        for direction in Direction::PLANE_HORIZONTAL {
            if self.is_room_id(
                grid,
                x + step_x(direction),
                y + step_z(direction),
                floor_num,
                room_id,
            ) {
                return Some(direction);
            }
        }
        None
    }

    /// `MansionGrid.setupThirdFloor` (`WoodlandMansionPieces`):
    /// promote one door-flagged 1x2 room of the second floor to the third-floor
    /// stairs, block the rest of the third floor and carve its corridor.
    fn setup_third_floor(&mut self, random: &mut WorldgenRandom) {
        let mut potential_rooms: Vec<(i32, i32)> = Vec::new();
        {
            let floor = &self.floor_rooms[1];
            for y in 0..self.third_floor_grid.height {
                for x in 0..self.third_floor_grid.width {
                    let room_data = floor.get(x, y);
                    let room_type = room_data & ROOM_TYPE_MASK;
                    if room_type == ROOM_1X2 && (room_data & ROOM_DOOR_FLAG) == ROOM_DOOR_FLAG {
                        potential_rooms.push((x, y));
                    }
                }
            }
        }

        if potential_rooms.is_empty() {
            self.third_floor_grid.set_range(
                0,
                0,
                self.third_floor_grid.width,
                self.third_floor_grid.height,
                BLOCKED,
            );
        } else {
            let (room_x, room_y) =
                potential_rooms[random.next_int_bound(potential_rooms.len() as i32) as usize];
            let room_data = self.floor_rooms[1].get(room_x, room_y);
            self.floor_rooms[1]
                .set(room_x, room_y, room_data | ROOM_STAIRS_FLAG);
            let room_dir = self
                .get_1x2_room_direction(&self.base_grid, room_x, room_y, 1, room_data & ROOM_ID_MASK)
                .expect("door-flagged 1x2 room has a neighbouring room cell");
            let room_end_x = room_x + step_x(room_dir);
            let room_end_y = room_y + step_z(room_dir);

            for y in 0..self.third_floor_grid.height {
                for x in 0..self.third_floor_grid.width {
                    if !is_house(&self.base_grid, x, y) {
                        self.third_floor_grid.set(x, y, BLOCKED);
                    } else if x == room_x && y == room_y {
                        self.third_floor_grid.set(x, y, START_ROOM);
                    } else if x == room_end_x && y == room_end_y {
                        self.third_floor_grid.set(x, y, START_ROOM);
                        self.floor_rooms[2].set(x, y, ROOM_CORRIDOR_FLAG);
                    }
                }
            }

            let mut potential_corridors: Vec<Direction> = Vec::new();
            for direction in Direction::PLANE_HORIZONTAL {
                if self
                    .third_floor_grid
                    .get(room_end_x + step_x(direction), room_end_y + step_z(direction))
                    == CLEAR
                {
                    potential_corridors.push(direction);
                }
            }

            if potential_corridors.is_empty() {
                self.third_floor_grid.set_range(
                    0,
                    0,
                    self.third_floor_grid.width,
                    self.third_floor_grid.height,
                    BLOCKED,
                );
                self.floor_rooms[1].set(room_x, room_y, room_data);
            } else {
                let corridor_dir = potential_corridors
                    [random.next_int_bound(potential_corridors.len() as i32) as usize];
                recursive_corridor(
                    &mut self.third_floor_grid,
                    random,
                    room_end_x + step_x(corridor_dir),
                    room_end_y + step_z(corridor_dir),
                    corridor_dir,
                    4,
                );

                while clean_edges(&mut self.third_floor_grid) {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// FloorRoomCollection
// ---------------------------------------------------------------------------

/// `FloorRoomCollection` (`WoodlandMansionPieces`): one template
/// name picker per room shape, per floor. The per-shape draws happen in the
/// caller's branch order, so implementations must keep the `nextInt` calls
/// exactly where vanilla has them.
trait FloorRoomCollection {
    fn get_1x1(&self, random: &mut WorldgenRandom) -> String;
    fn get_1x1_secret(&self, random: &mut WorldgenRandom) -> String;
    fn get_1x2_side_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String;
    fn get_1x2_front_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String;
    fn get_1x2_secret(&self, random: &mut WorldgenRandom) -> String;
    fn get_2x2(&self, random: &mut WorldgenRandom) -> String;
    fn get_2x2_secret(&self, random: &mut WorldgenRandom) -> String;
}

/// `FirstFloorRoomCollection` (`WoodlandMansionPieces`).
struct FirstFloorRoomCollection;

impl FloorRoomCollection for FirstFloorRoomCollection {
    fn get_1x1(&self, random: &mut WorldgenRandom) -> String {
        format!("1x1_a{}", random.next_int_bound(5) + 1)
    }

    fn get_1x1_secret(&self, random: &mut WorldgenRandom) -> String {
        format!("1x1_as{}", random.next_int_bound(4) + 1)
    }

    fn get_1x2_side_entrance(&self, random: &mut WorldgenRandom, _is_stairs_room: bool) -> String {
        format!("1x2_a{}", random.next_int_bound(9) + 1)
    }

    fn get_1x2_front_entrance(&self, random: &mut WorldgenRandom, _is_stairs_room: bool) -> String {
        format!("1x2_b{}", random.next_int_bound(5) + 1)
    }

    fn get_1x2_secret(&self, random: &mut WorldgenRandom) -> String {
        format!("1x2_s{}", random.next_int_bound(2) + 1)
    }

    fn get_2x2(&self, random: &mut WorldgenRandom) -> String {
        format!("2x2_a{}", random.next_int_bound(4) + 1)
    }

    fn get_2x2_secret(&self, _random: &mut WorldgenRandom) -> String {
        "2x2_s1".to_string()
    }
}

/// `SecondFloorRoomCollection` (`WoodlandMansionPieces`).
struct SecondFloorRoomCollection;

impl FloorRoomCollection for SecondFloorRoomCollection {
    fn get_1x1(&self, random: &mut WorldgenRandom) -> String {
        format!("1x1_b{}", random.next_int_bound(5) + 1)
    }

    fn get_1x1_secret(&self, random: &mut WorldgenRandom) -> String {
        format!("1x1_as{}", random.next_int_bound(4) + 1)
    }

    fn get_1x2_side_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String {
        if is_stairs_room {
            "1x2_c_stairs".to_string()
        } else {
            format!("1x2_c{}", random.next_int_bound(4) + 1)
        }
    }

    fn get_1x2_front_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String {
        if is_stairs_room {
            "1x2_d_stairs".to_string()
        } else {
            format!("1x2_d{}", random.next_int_bound(5) + 1)
        }
    }

    fn get_1x2_secret(&self, random: &mut WorldgenRandom) -> String {
        // `nextInt(1)` is still a draw (`1x2_se1` either way).
        format!("1x2_se{}", random.next_int_bound(1) + 1)
    }

    fn get_2x2(&self, random: &mut WorldgenRandom) -> String {
        format!("2x2_b{}", random.next_int_bound(5) + 1)
    }

    fn get_2x2_secret(&self, _random: &mut WorldgenRandom) -> String {
        "2x2_s1".to_string()
    }
}

/// `ThirdFloorRoomCollection` (`WoodlandMansionPieces`): an
/// empty subclass of the second floor's collection.
struct ThirdFloorRoomCollection;

impl FloorRoomCollection for ThirdFloorRoomCollection {
    fn get_1x1(&self, random: &mut WorldgenRandom) -> String {
        SecondFloorRoomCollection.get_1x1(random)
    }

    fn get_1x1_secret(&self, random: &mut WorldgenRandom) -> String {
        SecondFloorRoomCollection.get_1x1_secret(random)
    }

    fn get_1x2_side_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String {
        SecondFloorRoomCollection.get_1x2_side_entrance(random, is_stairs_room)
    }

    fn get_1x2_front_entrance(&self, random: &mut WorldgenRandom, is_stairs_room: bool) -> String {
        SecondFloorRoomCollection.get_1x2_front_entrance(random, is_stairs_room)
    }

    fn get_1x2_secret(&self, random: &mut WorldgenRandom) -> String {
        SecondFloorRoomCollection.get_1x2_secret(random)
    }

    fn get_2x2(&self, random: &mut WorldgenRandom) -> String {
        SecondFloorRoomCollection.get_2x2(random)
    }

    fn get_2x2_secret(&self, random: &mut WorldgenRandom) -> String {
        SecondFloorRoomCollection.get_2x2_secret(random)
    }
}

// ---------------------------------------------------------------------------
// WoodlandMansionPiece
// ---------------------------------------------------------------------------

/// `makeSettings` (`WoodlandMansionPieces`):
/// `new StructurePlaceSettings().setIgnoreEntities(true).setRotation(rotation)
/// .setMirror(mirror).addProcessor(BlockIgnoreProcessor.STRUCTURE_BLOCK)`.
fn make_settings(mirror: Mirror, rotation: Rotation) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings
        .set_ignore_entities(true)
        .set_rotation(rotation)
        .set_mirror(mirror);
    // `BlockIgnoreProcessor.STRUCTURE_BLOCK` (`BlockIgnoreProcessor`).
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor {
        blocks: vec!["minecraft:structure_block".to_string()],
    }));
    settings
}

/// `WoodlandMansionPiece.handleDataMarker`
/// (`WoodlandMansionPieces`): chest markers get a
/// rotation-facing chest with the mansion loot table; the mob markers spawn a
/// persistence-required evoker/vindicator, or one to three allays, and clear
/// the marker block.
fn handle_data_marker(
    rotation: Rotation,
    state: &PieceState,
    marker_id: &str,
    position: BlockPos,
    level: &mut dyn StructureLevel,
    random: &mut WorldgenRandom,
    chunk_bb: &BoundingBox,
) {
    if marker_id.starts_with("Chest") {
        let mut chest_state = block("minecraft:chest").default_state();
        let facing = match marker_id {
            "ChestWest" => Some(rotation.rotate_direction(Direction::West)),
            "ChestEast" => Some(rotation.rotate_direction(Direction::East)),
            "ChestSouth" => Some(rotation.rotate_direction(Direction::South)),
            "ChestNorth" => Some(rotation.rotate_direction(Direction::North)),
            _ => None,
        };
        if let Some(direction) = facing {
            chest_state = chest_state
                .with_property("facing", direction.name())
                .unwrap_or(chest_state);
        }
        // `this.createChest(level, chunkBB, random, position,
        // BuiltInLootTables.WOODLAND_MANSION, chestState)`
        // (`WoodlandMansionPieces`).
        create_chest_at(
            state,
            level,
            chunk_bb,
            random,
            position,
            "minecraft:chests/woodland_mansion",
            Some(chest_state),
        );
    } else {
        let mut mobs: Vec<&'static str> = Vec::new();
        match marker_id {
            "Mage" => mobs.push("minecraft:evoker"),
            "Warrior" => mobs.push("minecraft:vindicator"),
            "Group of Allays" => {
                // `level.getRandom().nextInt(3) + 1`.
                let number_of_allays = level.random().next_int_bound(3) + 1;
                for _ in 0..number_of_allays {
                    mobs.push("minecraft:allay");
                }
            }
            _ => return,
        }
        for mob_type in mobs {
            // `mob.setPersistenceRequired()` + `mob.snapTo(position, 0, 0)` +
            // `mob.finalizeSpawn(level, level.getCurrentDifficultyAt(
            // mob.blockPosition()), STRUCTURE, null)` +
            // `level.addFreshEntityWithPassengers(mob)` +
            // `level.setBlock(position, AIR, 2)`
            // (`WoodlandMansionPieces`).
            //
            // `snapTo(BlockPos, 0, 0)` is `Vec3.atBottomCenterOf`
            // (`Entity`, `Vec3`): block corner + 0.5
            // on X and Z, the block's own Y.
            let mut nbt = Compound::new();
            nbt.insert("PersistenceRequired", Tag::Byte(1));
            // `finalizeSpawn` draws from `level.getRandom()` — the region
            // random, not the decoration one (`Mob`). The evoker and
            // vindicator run `Raider.finalizeSpawn` (`CanJoinRaid`), start from
            // their own `FOLLOW_RANGE` 12, and the vindicator adds its iron axe
            // and enchant roll (`Vindicator`).
            let finalized = finalize_structure_entity(level, mob_type, position, nbt);
            finalized.add_to(
                level,
                mob_type,
                position.x as f64 + 0.5,
                position.y as f64,
                position.z as f64 + 0.5,
            );
            level.set_block_state(position, block("minecraft:air").default_state());
        }
    }
}

/// `WoodlandMansionPiece` (`WoodlandMansionPieces`): a template
/// piece with the mansion's data markers. `addAdditionalSaveData`/
/// `makeTemplateLocation` have no port analogue (serialization is a later
/// wave), so only the constructors' placement state is kept.
pub struct WoodlandMansionPiece {
    state: PieceState,
    base: TemplatePieceBase,
}

impl WoodlandMansionPiece {
    /// `WoodlandMansionPiece(manager, templateName, position, rotation)`
    /// (`WoodlandMansionPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_name: &str,
        position: BlockPos,
        rotation: Rotation,
    ) -> Self {
        Self::with_mirror(templates, template_name, position, rotation, Mirror::None)
    }

    /// `WoodlandMansionPiece(manager, templateName, position, rotation, mirror)`
    /// (`WoodlandMansionPieces`): `makeLocation` =
    /// `Identifier.withDefaultNamespace("woodland_mansion/" + templateName)`,
    /// `genDepth` 0, `setOrientation(Direction.NORTH)` inside
    /// `TemplateStructurePiece`.
    pub fn with_mirror(
        templates: &StructureTemplateManager,
        template_name: &str,
        position: BlockPos,
        rotation: Rotation,
        mirror: Mirror,
    ) -> Self {
        let settings = make_settings(mirror, rotation);
        let location = format!("minecraft:woodland_mansion/{template_name}");
        let template = templates
            .get_or_create(&location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = template_bounding_box(&template, position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(location, template, settings, position),
        }
    }
}

impl StructurePiece for WoodlandMansionPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.WOODLAND_MANSION_PIECE` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "WMP"
    }

    /// `TemplateStructurePiece.postProcess` (`TemplateStructurePiece`):
    /// `WoodlandMansionPiece` adds no override, so this is plain template
    /// placement plus `handleDataMarker`.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        let rotation = self.base.place_settings.borrow().rotation;
        self.base.post_process_template(
            &self.state,
            level,
            random,
            chunk_bb,
            reference_pos,
            |marker, position, level, random, chunk_bb| {
                handle_data_marker(
                    rotation, &self.state, marker, position, level, random, chunk_bb,
                );
            },
        );
    }
}

// ---------------------------------------------------------------------------
// MansionPiecePlacer
// ---------------------------------------------------------------------------

/// `PlacementData` (`WoodlandMansionPieces`): the cursor the
/// outer-wall walker carries (grid position, facing, wall template).
struct PlacementData {
    rotation: Rotation,
    position: BlockPos,
    wall_type: &'static str,
}

/// `MansionPiecePlacer` (`WoodlandMansionPieces`). The vanilla
/// `RandomSource` field stays a method parameter so the grid and the placer
/// can share one mutable borrow.
struct MansionPiecePlacer<'a> {
    templates: &'a StructureTemplateManager,
    /// `startX` (`WoodlandMansionPieces`), set in `createMansion`.
    start_x: i32,
    /// `startY` (`WoodlandMansionPieces`).
    start_y: i32,
}

impl<'a> MansionPiecePlacer<'a> {
    /// `MansionPiecePlacer(StructureTemplateManager, RandomSource)`
    /// (`WoodlandMansionPieces`).
    fn new(templates: &'a StructureTemplateManager) -> Self {
        Self {
            templates,
            start_x: 0,
            start_y: 0,
        }
    }

    /// `MansionPiecePlacer.createMansion` (`WoodlandMansionPieces`).
    fn create_mansion(
        &mut self,
        origin: BlockPos,
        rotation: Rotation,
        pieces: &mut Vec<WoodlandMansionPiece>,
        mansion: &MansionGrid,
        random: &mut WorldgenRandom,
    ) {
        let mut data = PlacementData {
            position: origin,
            rotation,
            wall_type: "wall_flat",
        };
        let mut second_data = PlacementData {
            position: BlockPos::ZERO,
            rotation,
            wall_type: "wall_window",
        };
        self.entrance(pieces, &mut data);
        second_data.position = above(data.position, 8);
        second_data.rotation = data.rotation;
        second_data.wall_type = "wall_window";

        let base_grid = &mansion.base_grid;
        let third_grid = &mansion.third_floor_grid;
        self.start_x = mansion.entrance_x + 1;
        self.start_y = mansion.entrance_y + 1;
        let end_x = mansion.entrance_x + 1;
        let end_y = mansion.entrance_y;
        self.traverse_outer_walls(
            pieces,
            &mut data,
            base_grid,
            Direction::South,
            self.start_x,
            self.start_y,
            end_x,
            end_y,
        );
        self.traverse_outer_walls(
            pieces,
            &mut second_data,
            base_grid,
            Direction::South,
            self.start_x,
            self.start_y,
            end_x,
            end_y,
        );

        // `thirdData` is built from `data` *after* the wall walk moved it.
        let mut third_data = PlacementData {
            position: above(data.position, 19),
            rotation: data.rotation,
            wall_type: "wall_window",
        };
        let mut done = false;
        for y in 0..third_grid.height {
            if done {
                break;
            }
            for x in (0..third_grid.width).rev() {
                if done {
                    break;
                }
                if is_house(third_grid, x, y) {
                    third_data.position = relative(
                        third_data.position,
                        rotation.rotate_direction(Direction::South),
                        8 + (y - self.start_y) * 8,
                    );
                    third_data.position = relative(
                        third_data.position,
                        rotation.rotate_direction(Direction::East),
                        (x - self.start_x) * 8,
                    );
                    self.traverse_wall_piece(pieces, &mut third_data);
                    self.traverse_outer_walls(
                        pieces,
                        &mut third_data,
                        third_grid,
                        Direction::South,
                        x,
                        y,
                        x,
                        y,
                    );
                    done = true;
                }
            }
        }

        self.create_roof(pieces, above(origin, 16), rotation, base_grid, Some(third_grid));
        self.create_roof(pieces, above(origin, 27), rotation, third_grid, None);

        let first = FirstFloorRoomCollection;
        let second = SecondFloorRoomCollection;
        let third = ThirdFloorRoomCollection;
        let room_collections: [&dyn FloorRoomCollection; 3] = [&first, &second, &third];

        for floor_num in 0..3usize {
            let floor_origin = above(origin, 8 * floor_num as i32 + if floor_num == 2 { 3 } else { 0 });
            let rooms = &mansion.floor_rooms[floor_num];
            let grid = if floor_num == 2 { third_grid } else { base_grid };
            let south_piece = if floor_num == 0 {
                "carpet_south_1"
            } else {
                "carpet_south_2"
            };
            let west_piece = if floor_num == 0 {
                "carpet_west_1"
            } else {
                "carpet_west_2"
            };

            for y in 0..grid.height {
                for x in 0..grid.width {
                    if grid.get(x, y) == CORRIDOR {
                        let mut pos = relative(
                            floor_origin,
                            rotation.rotate_direction(Direction::South),
                            8 + (y - self.start_y) * 8,
                        );
                        pos = relative(
                            pos,
                            rotation.rotate_direction(Direction::East),
                            (x - self.start_x) * 8,
                        );
                        pieces.push(WoodlandMansionPiece::new(
                            self.templates,
                            "corridor_floor",
                            pos,
                            rotation,
                        ));
                        if grid.get(x, y - 1) == CORRIDOR
                            || (rooms.get(x, y - 1) & ROOM_CORRIDOR_FLAG) == ROOM_CORRIDOR_FLAG
                        {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "carpet_north",
                                above(relative(pos, rotation.rotate_direction(Direction::East), 1), 1),
                                rotation,
                            ));
                        }
                        if grid.get(x + 1, y) == CORRIDOR
                            || (rooms.get(x + 1, y) & ROOM_CORRIDOR_FLAG) == ROOM_CORRIDOR_FLAG
                        {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "carpet_east",
                                above(
                                    relative(
                                        relative(pos, rotation.rotate_direction(Direction::South), 1),
                                        rotation.rotate_direction(Direction::East),
                                        5,
                                    ),
                                    1,
                                ),
                                rotation,
                            ));
                        }
                        if grid.get(x, y + 1) == CORRIDOR
                            || (rooms.get(x, y + 1) & ROOM_CORRIDOR_FLAG) == ROOM_CORRIDOR_FLAG
                        {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                south_piece,
                                relative(
                                    relative(pos, rotation.rotate_direction(Direction::South), 5),
                                    rotation.rotate_direction(Direction::West),
                                    1,
                                ),
                                rotation,
                            ));
                        }
                        if grid.get(x - 1, y) == CORRIDOR
                            || (rooms.get(x - 1, y) & ROOM_CORRIDOR_FLAG) == ROOM_CORRIDOR_FLAG
                        {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                west_piece,
                                relative(
                                    relative(pos, rotation.rotate_direction(Direction::West), 1),
                                    rotation.rotate_direction(Direction::North),
                                    1,
                                ),
                                rotation,
                            ));
                        }
                    }
                }
            }

            let wall_piece = if floor_num == 0 {
                "indoors_wall_1"
            } else {
                "indoors_wall_2"
            };
            let door_piece = if floor_num == 0 {
                "indoors_door_1"
            } else {
                "indoors_door_2"
            };
            let mut door_dirs: Vec<Direction> = Vec::new();

            for y in 0..grid.height {
                for x in 0..grid.width {
                    let mut third_floor_start_room =
                        floor_num == 2 && grid.get(x, y) == START_ROOM;
                    if grid.get(x, y) == ROOM || third_floor_start_room {
                        let room_data = rooms.get(x, y);
                        let room_type = room_data & ROOM_TYPE_MASK;
                        let room_id = room_data & ROOM_ID_MASK;
                        third_floor_start_room = third_floor_start_room
                            && (room_data & ROOM_CORRIDOR_FLAG) == ROOM_CORRIDOR_FLAG;
                        door_dirs.clear();
                        if (room_data & ROOM_DOOR_FLAG) == ROOM_DOOR_FLAG {
                            for direction in Direction::PLANE_HORIZONTAL {
                                if grid.get(
                                    x + step_x(direction),
                                    y + step_z(direction),
                                ) == CORRIDOR
                                {
                                    door_dirs.push(direction);
                                }
                            }
                        }

                        let door_dir = if !door_dirs.is_empty() {
                            Some(
                                door_dirs
                                    [random.next_int_bound(door_dirs.len() as i32) as usize],
                            )
                        } else if (room_data & ROOM_ORIGIN_FLAG) == ROOM_ORIGIN_FLAG {
                            Some(Direction::Up)
                        } else {
                            None
                        };

                        let mut room_pos = relative(
                            floor_origin,
                            rotation.rotate_direction(Direction::South),
                            8 + (y - self.start_y) * 8,
                        );
                        room_pos = relative(
                            room_pos,
                            rotation.rotate_direction(Direction::East),
                            -1 + (x - self.start_x) * 8,
                        );

                        if is_house(grid, x - 1, y)
                            && !mansion.is_room_id(grid, x - 1, y, floor_num, room_id)
                        {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                if door_dir == Some(Direction::West) {
                                    door_piece
                                } else {
                                    wall_piece
                                },
                                room_pos,
                                rotation,
                            ));
                        }
                        if grid.get(x + 1, y) == CORRIDOR && !third_floor_start_room {
                            let pos = relative(
                                room_pos,
                                rotation.rotate_direction(Direction::East),
                                8,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                if door_dir == Some(Direction::East) {
                                    door_piece
                                } else {
                                    wall_piece
                                },
                                pos,
                                rotation,
                            ));
                        }
                        if is_house(grid, x, y + 1)
                            && !mansion.is_room_id(grid, x, y + 1, floor_num, room_id)
                        {
                            let pos = relative(
                                relative(room_pos, rotation.rotate_direction(Direction::South), 7),
                                rotation.rotate_direction(Direction::East),
                                7,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                if door_dir == Some(Direction::South) {
                                    door_piece
                                } else {
                                    wall_piece
                                },
                                pos,
                                rotation.get_rotated(Rotation::Clockwise90),
                            ));
                        }
                        if grid.get(x, y - 1) == CORRIDOR && !third_floor_start_room {
                            let pos = relative(
                                relative(room_pos, rotation.rotate_direction(Direction::North), 1),
                                rotation.rotate_direction(Direction::East),
                                7,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                if door_dir == Some(Direction::North) {
                                    door_piece
                                } else {
                                    wall_piece
                                },
                                pos,
                                rotation.get_rotated(Rotation::Clockwise90),
                            ));
                        }

                        if room_type == ROOM_1X1 {
                            self.add_room_1x1(
                                pieces,
                                room_pos,
                                rotation,
                                door_dir,
                                room_collections[floor_num],
                                random,
                            );
                        } else if room_type == ROOM_1X2 && door_dir.is_some() {
                            let room_dir =
                                mansion.get_1x2_room_direction(grid, x, y, floor_num, room_id);
                            let is_stairs_room =
                                (room_data & ROOM_STAIRS_FLAG) == ROOM_STAIRS_FLAG;
                            self.add_room_1x2(
                                pieces,
                                room_pos,
                                rotation,
                                room_dir,
                                door_dir,
                                room_collections[floor_num],
                                is_stairs_room,
                                random,
                            );
                        } else if room_type == ROOM_2X2
                            && door_dir.is_some()
                            && door_dir != Some(Direction::Up)
                        {
                            let mut room_dir = door_dir.unwrap().get_clockwise();
                            if !mansion.is_room_id(
                                grid,
                                x + step_x(room_dir),
                                y + step_z(room_dir),
                                floor_num,
                                room_id,
                            ) {
                                room_dir = room_dir.opposite();
                            }
                            self.add_room_2x2(
                                pieces,
                                room_pos,
                                rotation,
                                room_dir,
                                door_dir,
                                room_collections[floor_num],
                                random,
                            );
                        } else if room_type == ROOM_2X2 && door_dir == Some(Direction::Up) {
                            self.add_room_2x2_secret(
                                pieces,
                                room_pos,
                                rotation,
                                room_collections[floor_num],
                                random,
                            );
                        }
                    }
                }
            }
        }
    }

    /// `MansionPiecePlacer.traverseOuterWalls`
    /// (`WoodlandMansionPieces`): follow the wall of the layout
    /// (do-while shape) until back at the start cell facing the start heading.
    #[allow(clippy::too_many_arguments)]
    fn traverse_outer_walls(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        data: &mut PlacementData,
        grid: &SimpleGrid,
        grid_direction: Direction,
        start_x: i32,
        start_y: i32,
        end_x: i32,
        end_y: i32,
    ) {
        let mut grid_x = start_x;
        let mut grid_y = start_y;
        let mut grid_direction = grid_direction;
        let start_direction = grid_direction;

        loop {
            if !is_house(
                grid,
                grid_x + step_x(grid_direction),
                grid_y + step_z(grid_direction),
            ) {
                self.traverse_turn(pieces, data);
                grid_direction = grid_direction.get_clockwise();
                if grid_x != end_x || grid_y != end_y || start_direction != grid_direction {
                    self.traverse_wall_piece(pieces, data);
                }
            } else if is_house(
                grid,
                grid_x + step_x(grid_direction),
                grid_y + step_z(grid_direction),
            ) && is_house(
                grid,
                grid_x + step_x(grid_direction) + step_x(grid_direction.get_counter_clockwise()),
                grid_y + step_z(grid_direction) + step_z(grid_direction.get_counter_clockwise()),
            ) {
                self.traverse_inner_turn(pieces, data);
                grid_x += step_x(grid_direction);
                grid_y += step_z(grid_direction);
                grid_direction = grid_direction.get_counter_clockwise();
            } else {
                grid_x += step_x(grid_direction);
                grid_y += step_z(grid_direction);
                if grid_x != end_x || grid_y != end_y || start_direction != grid_direction {
                    self.traverse_wall_piece(pieces, data);
                }
            }

            if grid_x == end_x && grid_y == end_y && start_direction == grid_direction {
                break;
            }
        }
    }

    /// `MansionPiecePlacer.createRoof` (`WoodlandMansionPieces`):
    /// three passes over the grid — roof fronts of uncovered cells, small
    /// walls where the third floor sits above, then the corner pieces.
    fn create_roof(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        roof_origin: BlockPos,
        rotation: Rotation,
        grid: &SimpleGrid,
        above_grid: Option<&SimpleGrid>,
    ) {
        for y in 0..grid.height {
            for x in 0..grid.width {
                let position = relative(
                    relative(
                        roof_origin,
                        rotation.rotate_direction(Direction::South),
                        8 + (y - self.start_y) * 8,
                    ),
                    rotation.rotate_direction(Direction::East),
                    (x - self.start_x) * 8,
                );
                let is_above = above_grid.is_some_and(|above| is_house(above, x, y));
                if is_house(grid, x, y) && !is_above {
                    pieces.push(WoodlandMansionPiece::new(
                        self.templates,
                        "roof",
                        above(position, 3),
                        rotation,
                    ));
                    if !is_house(grid, x + 1, y) {
                        let p2 =
                            relative(position, rotation.rotate_direction(Direction::East), 6);
                        pieces.push(WoodlandMansionPiece::new(
                            self.templates,
                            "roof_front",
                            p2,
                            rotation,
                        ));
                    }
                    if !is_house(grid, x - 1, y) {
                        let p2 = relative(
                            relative(position, rotation.rotate_direction(Direction::East), 0),
                            rotation.rotate_direction(Direction::South),
                            7,
                        );
                        pieces.push(WoodlandMansionPiece::new(
                            self.templates,
                            "roof_front",
                            p2,
                            rotation.get_rotated(Rotation::Clockwise180),
                        ));
                    }
                    if !is_house(grid, x, y - 1) {
                        let p2 = relative(position, rotation.rotate_direction(Direction::West), 1);
                        pieces.push(WoodlandMansionPiece::new(
                            self.templates,
                            "roof_front",
                            p2,
                            rotation.get_rotated(Rotation::CounterClockwise90),
                        ));
                    }
                    if !is_house(grid, x, y + 1) {
                        let p2 = relative(
                            relative(position, rotation.rotate_direction(Direction::East), 6),
                            rotation.rotate_direction(Direction::South),
                            6,
                        );
                        pieces.push(WoodlandMansionPiece::new(
                            self.templates,
                            "roof_front",
                            p2,
                            rotation.get_rotated(Rotation::Clockwise90),
                        ));
                    }
                }
            }
        }

        if let Some(above_grid) = above_grid {
            for y in 0..grid.height {
                for x in 0..grid.width {
                    let position = relative(
                        relative(
                            roof_origin,
                            rotation.rotate_direction(Direction::South),
                            8 + (y - self.start_y) * 8,
                        ),
                        rotation.rotate_direction(Direction::East),
                        (x - self.start_x) * 8,
                    );
                    let is_above = is_house(above_grid, x, y);
                    if is_house(grid, x, y) && is_above {
                        if !is_house(grid, x + 1, y) {
                            let p2 = relative(
                                position,
                                rotation.rotate_direction(Direction::East),
                                7,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "small_wall",
                                p2,
                                rotation,
                            ));
                        }
                        if !is_house(grid, x - 1, y) {
                            let p2 = relative(
                                relative(
                                    position,
                                    rotation.rotate_direction(Direction::West),
                                    1,
                                ),
                                rotation.rotate_direction(Direction::South),
                                6,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "small_wall",
                                p2,
                                rotation.get_rotated(Rotation::Clockwise180),
                            ));
                        }
                        if !is_house(grid, x, y - 1) {
                            let p2 = relative(
                                relative(
                                    position,
                                    rotation.rotate_direction(Direction::West),
                                    0,
                                ),
                                rotation.rotate_direction(Direction::North),
                                1,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "small_wall",
                                p2,
                                rotation.get_rotated(Rotation::CounterClockwise90),
                            ));
                        }
                        if !is_house(grid, x, y + 1) {
                            let p2 = relative(
                                relative(
                                    position,
                                    rotation.rotate_direction(Direction::East),
                                    6,
                                ),
                                rotation.rotate_direction(Direction::South),
                                7,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "small_wall",
                                p2,
                                rotation.get_rotated(Rotation::Clockwise90),
                            ));
                        }
                        if !is_house(grid, x + 1, y) {
                            if !is_house(grid, x, y - 1) {
                                let p2 = relative(
                                    relative(
                                        position,
                                        rotation.rotate_direction(Direction::East),
                                        7,
                                    ),
                                    rotation.rotate_direction(Direction::North),
                                    2,
                                );
                                pieces.push(WoodlandMansionPiece::new(
                                    self.templates,
                                    "small_wall_corner",
                                    p2,
                                    rotation,
                                ));
                            }
                            if !is_house(grid, x, y + 1) {
                                let p2 = relative(
                                    relative(
                                        position,
                                        rotation.rotate_direction(Direction::East),
                                        8,
                                    ),
                                    rotation.rotate_direction(Direction::South),
                                    7,
                                );
                                pieces.push(WoodlandMansionPiece::new(
                                    self.templates,
                                    "small_wall_corner",
                                    p2,
                                    rotation.get_rotated(Rotation::Clockwise90),
                                ));
                            }
                        }
                        if !is_house(grid, x - 1, y) {
                            if !is_house(grid, x, y - 1) {
                                let p2 = relative(
                                    relative(
                                        position,
                                        rotation.rotate_direction(Direction::West),
                                        2,
                                    ),
                                    rotation.rotate_direction(Direction::North),
                                    1,
                                );
                                pieces.push(WoodlandMansionPiece::new(
                                    self.templates,
                                    "small_wall_corner",
                                    p2,
                                    rotation.get_rotated(Rotation::CounterClockwise90),
                                ));
                            }
                            if !is_house(grid, x, y + 1) {
                                let p2 = relative(
                                    relative(
                                        position,
                                        rotation.rotate_direction(Direction::West),
                                        1,
                                    ),
                                    rotation.rotate_direction(Direction::South),
                                    8,
                                );
                                pieces.push(WoodlandMansionPiece::new(
                                    self.templates,
                                    "small_wall_corner",
                                    p2,
                                    rotation.get_rotated(Rotation::Clockwise180),
                                ));
                            }
                        }
                    }
                }
            }
        }

        for y in 0..grid.height {
            for x in 0..grid.width {
                let position = relative(
                    relative(
                        roof_origin,
                        rotation.rotate_direction(Direction::South),
                        8 + (y - self.start_y) * 8,
                    ),
                    rotation.rotate_direction(Direction::East),
                    (x - self.start_x) * 8,
                );
                let is_above = above_grid.is_some_and(|above| is_house(above, x, y));
                if is_house(grid, x, y) && !is_above {
                    if !is_house(grid, x + 1, y) {
                        let p2 =
                            relative(position, rotation.rotate_direction(Direction::East), 6);
                        if !is_house(grid, x, y + 1) {
                            let p3 =
                                relative(p2, rotation.rotate_direction(Direction::South), 6);
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_corner",
                                p3,
                                rotation,
                            ));
                        } else if is_house(grid, x + 1, y + 1) {
                            let p3 =
                                relative(p2, rotation.rotate_direction(Direction::South), 5);
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_inner_corner",
                                p3,
                                rotation,
                            ));
                        }

                        if !is_house(grid, x, y - 1) {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_corner",
                                p2,
                                rotation.get_rotated(Rotation::CounterClockwise90),
                            ));
                        } else if is_house(grid, x + 1, y - 1) {
                            let p3 = relative(
                                relative(
                                    position,
                                    rotation.rotate_direction(Direction::East),
                                    9,
                                ),
                                rotation.rotate_direction(Direction::North),
                                2,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_inner_corner",
                                p3,
                                rotation.get_rotated(Rotation::Clockwise90),
                            ));
                        }
                    }

                    if !is_house(grid, x - 1, y) {
                        let p2 = relative(
                            relative(position, rotation.rotate_direction(Direction::East), 0),
                            rotation.rotate_direction(Direction::South),
                            0,
                        );
                        if !is_house(grid, x, y + 1) {
                            let p3 =
                                relative(p2, rotation.rotate_direction(Direction::South), 6);
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_corner",
                                p3,
                                rotation.get_rotated(Rotation::Clockwise90),
                            ));
                        } else if is_house(grid, x - 1, y + 1) {
                            let p3 = relative(
                                relative(p2, rotation.rotate_direction(Direction::South), 8),
                                rotation.rotate_direction(Direction::West),
                                3,
                            );
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_inner_corner",
                                p3,
                                rotation.get_rotated(Rotation::CounterClockwise90),
                            ));
                        }

                        if !is_house(grid, x, y - 1) {
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_corner",
                                p2,
                                rotation.get_rotated(Rotation::Clockwise180),
                            ));
                        } else if is_house(grid, x - 1, y - 1) {
                            let p3 = relative(p2, rotation.rotate_direction(Direction::South), 1);
                            pieces.push(WoodlandMansionPiece::new(
                                self.templates,
                                "roof_inner_corner",
                                p3,
                                rotation.get_rotated(Rotation::Clockwise180),
                            ));
                        }
                    }
                }
            }
        }
    }

    /// `MansionPiecePlacer.entrance` (`WoodlandMansionPieces`).
    fn entrance(&self, pieces: &mut Vec<WoodlandMansionPiece>, data: &mut PlacementData) {
        let west = data.rotation.rotate_direction(Direction::West);
        pieces.push(WoodlandMansionPiece::new(
            self.templates,
            "entrance",
            relative(data.position, west, 9),
            data.rotation,
        ));
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::South), 16);
    }

    /// `MansionPiecePlacer.traverseWallPiece` (`WoodlandMansionPieces`).
    fn traverse_wall_piece(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        data: &mut PlacementData,
    ) {
        pieces.push(WoodlandMansionPiece::new(
            self.templates,
            data.wall_type,
            relative(data.position, data.rotation.rotate_direction(Direction::East), 7),
            data.rotation,
        ));
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::South), 8);
    }

    /// `MansionPiecePlacer.traverseTurn` (`WoodlandMansionPieces`).
    fn traverse_turn(&self, pieces: &mut Vec<WoodlandMansionPiece>, data: &mut PlacementData) {
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::South), -1);
        pieces.push(WoodlandMansionPiece::new(
            self.templates,
            "wall_corner",
            data.position,
            data.rotation,
        ));
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::South), -7);
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::West), -6);
        data.rotation = data.rotation.get_rotated(Rotation::Clockwise90);
    }

    /// `MansionPiecePlacer.traverseInnerTurn` (`WoodlandMansionPieces`).
    fn traverse_inner_turn(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        data: &mut PlacementData,
    ) {
        let _ = pieces;
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::South), 6);
        data.position = relative(data.position, data.rotation.rotate_direction(Direction::East), 8);
        data.rotation = data.rotation.get_rotated(Rotation::CounterClockwise90);
    }

    /// `MansionPiecePlacer.addRoom1x1` (`WoodlandMansionPieces`).
    fn add_room_1x1(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        room_pos: BlockPos,
        rotation: Rotation,
        door_dir: Option<Direction>,
        rooms: &dyn FloorRoomCollection,
        random: &mut WorldgenRandom,
    ) {
        let mut piece_rot = Rotation::None;
        let mut room_type = rooms.get_1x1(random);
        if door_dir != Some(Direction::East) {
            match door_dir {
                Some(Direction::North) => {
                    piece_rot = piece_rot.get_rotated(Rotation::CounterClockwise90);
                }
                Some(Direction::West) => {
                    piece_rot = piece_rot.get_rotated(Rotation::Clockwise180);
                }
                Some(Direction::South) => {
                    piece_rot = piece_rot.get_rotated(Rotation::Clockwise90);
                }
                _ => room_type = rooms.get_1x1_secret(random),
            }
        }

        let orientation = StructureTemplate::zero_position_with_transform(
            BlockPos::new(1, 0, 0),
            Mirror::None,
            piece_rot,
            7,
            7,
        );
        let piece_rot = piece_rot.get_rotated(rotation);
        let orientation = pos_rotate(orientation, rotation);
        let pos = offset(room_pos, orientation.x, 0, orientation.z);
        pieces.push(WoodlandMansionPiece::new(
            self.templates,
            &room_type,
            pos,
            piece_rot,
        ));
    }

    /// `MansionPiecePlacer.addRoom1x2` (`WoodlandMansionPieces`).
    ///
    /// The `get1x2*` template picks draw the random inside every branch; the
    /// branch order is the draw order.
    #[allow(clippy::too_many_arguments)]
    fn add_room_1x2(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        room_pos: BlockPos,
        rotation: Rotation,
        room_dir: Option<Direction>,
        door_dir: Option<Direction>,
        rooms: &dyn FloorRoomCollection,
        is_stairs_room: bool,
        random: &mut WorldgenRandom,
    ) {
        if door_dir == Some(Direction::East) && room_dir == Some(Direction::South) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 1);
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation,
            ));
        } else if door_dir == Some(Direction::East) && room_dir == Some(Direction::North) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 1),
                rotation.rotate_direction(Direction::South),
                6,
            );
            pieces.push(WoodlandMansionPiece::with_mirror(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation,
                Mirror::LeftRight,
            ));
        } else if door_dir == Some(Direction::West) && room_dir == Some(Direction::North) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 7),
                rotation.rotate_direction(Direction::South),
                6,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise180),
            ));
        } else if door_dir == Some(Direction::West) && room_dir == Some(Direction::South) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 7);
            pieces.push(WoodlandMansionPiece::with_mirror(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation,
                Mirror::FrontBack,
            ));
        } else if door_dir == Some(Direction::South) && room_dir == Some(Direction::East) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 1);
            pieces.push(WoodlandMansionPiece::with_mirror(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise90),
                Mirror::LeftRight,
            ));
        } else if door_dir == Some(Direction::South) && room_dir == Some(Direction::West) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 7);
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise90),
            ));
        } else if door_dir == Some(Direction::North) && room_dir == Some(Direction::West) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 7),
                rotation.rotate_direction(Direction::South),
                6,
            );
            pieces.push(WoodlandMansionPiece::with_mirror(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise90),
                Mirror::FrontBack,
            ));
        } else if door_dir == Some(Direction::North) && room_dir == Some(Direction::East) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 1),
                rotation.rotate_direction(Direction::South),
                6,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_side_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::CounterClockwise90),
            ));
        } else if door_dir == Some(Direction::South) && room_dir == Some(Direction::North) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 1),
                rotation.rotate_direction(Direction::North),
                8,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_front_entrance(random, is_stairs_room),
                pos,
                rotation,
            ));
        } else if door_dir == Some(Direction::North) && room_dir == Some(Direction::South) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 7),
                rotation.rotate_direction(Direction::South),
                14,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_front_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise180),
            ));
        } else if door_dir == Some(Direction::West) && room_dir == Some(Direction::East) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 15);
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_front_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::Clockwise90),
            ));
        } else if door_dir == Some(Direction::East) && room_dir == Some(Direction::West) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::West), 7),
                rotation.rotate_direction(Direction::South),
                6,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_front_entrance(random, is_stairs_room),
                pos,
                rotation.get_rotated(Rotation::CounterClockwise90),
            ));
        } else if door_dir == Some(Direction::Up) && room_dir == Some(Direction::East) {
            let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 15);
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_secret(random),
                pos,
                rotation.get_rotated(Rotation::Clockwise90),
            ));
        } else if door_dir == Some(Direction::Up) && room_dir == Some(Direction::South) {
            let pos = relative(
                relative(room_pos, rotation.rotate_direction(Direction::East), 1),
                rotation.rotate_direction(Direction::North),
                0,
            );
            pieces.push(WoodlandMansionPiece::new(
                self.templates,
                &rooms.get_1x2_secret(random),
                pos,
                rotation,
            ));
        }
    }

    /// `MansionPiecePlacer.addRoom2x2` (`WoodlandMansionPieces`).
    #[allow(clippy::too_many_arguments)]
    fn add_room_2x2(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        room_pos: BlockPos,
        rotation: Rotation,
        room_dir: Direction,
        door_dir: Option<Direction>,
        rooms: &dyn FloorRoomCollection,
        random: &mut WorldgenRandom,
    ) {
        let mut east = 0;
        let mut south = 0;
        let mut rot = rotation;
        let mut mirror = Mirror::None;
        if door_dir == Some(Direction::East) && room_dir == Direction::South {
            east = -7;
        } else if door_dir == Some(Direction::East) && room_dir == Direction::North {
            east = -7;
            south = 6;
            mirror = Mirror::LeftRight;
        } else if door_dir == Some(Direction::North) && room_dir == Direction::East {
            east = 1;
            south = 14;
            rot = rotation.get_rotated(Rotation::CounterClockwise90);
        } else if door_dir == Some(Direction::North) && room_dir == Direction::West {
            east = 7;
            south = 14;
            rot = rotation.get_rotated(Rotation::CounterClockwise90);
            mirror = Mirror::LeftRight;
        } else if door_dir == Some(Direction::South) && room_dir == Direction::West {
            east = 7;
            south = -8;
            rot = rotation.get_rotated(Rotation::Clockwise90);
        } else if door_dir == Some(Direction::South) && room_dir == Direction::East {
            east = 1;
            south = -8;
            rot = rotation.get_rotated(Rotation::Clockwise90);
            mirror = Mirror::LeftRight;
        } else if door_dir == Some(Direction::West) && room_dir == Direction::North {
            east = 15;
            south = 6;
            rot = rotation.get_rotated(Rotation::Clockwise180);
        } else if door_dir == Some(Direction::West) && room_dir == Direction::South {
            east = 15;
            mirror = Mirror::FrontBack;
        }

        let pos = relative(
            relative(
                room_pos,
                rotation.rotate_direction(Direction::East),
                east,
            ),
            rotation.rotate_direction(Direction::South),
            south,
        );
        pieces.push(WoodlandMansionPiece::with_mirror(
            self.templates,
            &rooms.get_2x2(random),
            pos,
            rot,
            mirror,
        ));
    }

    /// `MansionPiecePlacer.addRoom2x2Secret`
    /// (`WoodlandMansionPieces`).
    fn add_room_2x2_secret(
        &self,
        pieces: &mut Vec<WoodlandMansionPiece>,
        room_pos: BlockPos,
        rotation: Rotation,
        rooms: &dyn FloorRoomCollection,
        random: &mut WorldgenRandom,
    ) {
        let pos = relative(room_pos, rotation.rotate_direction(Direction::East), 1);
        pieces.push(WoodlandMansionPiece::with_mirror(
            self.templates,
            &rooms.get_2x2_secret(random),
            pos,
            rotation,
            Mirror::None,
        ));
    }
}

/// `WoodlandMansionPieces.generateMansion` (`WoodlandMansionPieces`).
pub fn generate_mansion(
    structure_template_manager: &StructureTemplateManager,
    origin: BlockPos,
    rotation: Rotation,
    pieces: &mut Vec<WoodlandMansionPiece>,
    random: &mut WorldgenRandom,
) {
    let grid = MansionGrid::new(random);
    let mut placer = MansionPiecePlacer::new(structure_template_manager);
    placer.create_mansion(origin, rotation, pieces, &grid, random);
}

// ---------------------------------------------------------------------------
// WoodlandMansionStructure
// ---------------------------------------------------------------------------

/// `WoodlandMansionStructure` (`WoodlandMansionStructure`).
pub struct WoodlandMansionStructure;

impl WoodlandMansionStructure {
    /// `WoodlandMansionStructure.CODEC = simpleCodec(...)`
    /// (`WoodlandMansionStructure`): only the shared structure
    /// settings, no extra config.
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

/// `BlockState.liquid()` as the mansion uses it (`WoodlandMansionStructure`):
/// water or lava (`buried_treasure.rs` keeps the same helper).
fn is_liquid(state: BlockState) -> bool {
    let b = state.block();
    b == block("minecraft:water") || b == block("minecraft:lava")
}

impl StructureBehavior for WoodlandMansionStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:woodland_mansion"
    }

    /// `WoodlandMansionStructure.findGenerationPoint`
    /// (`WoodlandMansionStructure`): `getLowestYIn5by5BoxOffset7Blocks`
    /// under 60 skips the mansion entirely.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        // `Rotation.getRandom(context.random())` (`Rotation`).
        let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
        let start_pos = ctx.get_lowest_y_in_5by5_box_offset_7_blocks(rotation, rs);
        if start_pos.y < 60 {
            return None;
        }
        Some(GenerationStub::deferred(start_pos, move |builder| {
            let mut wm_pieces: Vec<WoodlandMansionPiece> = Vec::new();
            generate_mansion(ctx.templates, start_pos, rotation, &mut wm_pieces, random);
            for piece in wm_pieces {
                builder.add_piece(Box::new(piece));
            }
        }))
    }

    /// `WoodlandMansionStructure.afterPlace` (`WoodlandMansionStructure`):
    /// for every non-air block of the chunk box inside both the structure box
    /// and a piece, fill the column below with cobblestone down to the first
    /// non-empty, non-liquid block (stopping at the world floor).
    fn after_place(
        &self,
        level: &mut dyn StructureLevel,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        pieces: &PiecesContainer,
    ) {
        let min_y = level.min_y();
        let bounding_box = pieces.calculate_bounding_box();
        let y_start = bounding_box.min_y;

        for x in chunk_bb.min_x..=chunk_bb.max_x {
            for z in chunk_bb.min_z..=chunk_bb.max_z {
                let pos = BlockPos::new(x, y_start, z);
                if !level.block_state(pos).is_air()
                    && bounding_box.is_inside_pos(pos)
                    && pieces.is_inside_piece(pos)
                {
                    let mut y = y_start - 1;
                    while y > min_y {
                        let pos = BlockPos::new(x, y, z);
                        let state = level.block_state(pos);
                        if !state.is_air() && !is_liquid(state) {
                            break;
                        }
                        level.set_block_state(pos, block("minecraft:cobblestone").default_state());
                        y -= 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod marker_tests {
    use super::*;
    use crate::structure::test_support::TestLevel;
    use mc_random::RandomSource;

    fn spawn(marker: &str, seed: i64) -> TestLevel {
        let mut level = TestLevel::new(seed);
        let bb = BoundingBox::infinite();
        let state = PieceState::new(0, bb);
        let mut random = WorldgenRandom::new(RandomSource::create(1));
        handle_data_marker(Rotation::None, &state, marker, BlockPos::new(4, 70, 4), &mut level, &mut random, &bb);
        level
    }

    /// `WoodlandMansionPieces`: the evoker is finalized (`Raider.finalizeSpawn`, `Mob.finalizeSpawn`)
    /// with its own `FOLLOW_RANGE` 12 (`Evoker`).
    #[test]
    fn the_mansion_evoker_follows_at_12_and_may_join_raids() {
        let level = spawn("Mage", 21);
        let (ty, _, _, _, nbt) = &level.entities[0];
        assert_eq!(ty, "minecraft:evoker");
        let nbt = nbt.as_ref().unwrap();
        assert_eq!(nbt.get_bool("CanJoinRaid"), Some(true));
        let follow = nbt.get_list("attributes").unwrap().iter().next().unwrap().as_compound().unwrap().clone();
        assert_eq!(follow.get_double("base"), Some(12.0));
        assert_eq!(nbt.get_byte("PersistenceRequired"), Some(1));
    }

    /// The vindicator draws one more float than the evoker: `populateDefaultEquipmentEnchantments` on the axe
    /// (`Vindicator`, `Mob`), and carries the axe in `equipment.mainhand`.
    #[test]
    fn the_mansion_vindicator_draws_its_enchant_roll() {
        let mut level = spawn("Warrior", 22);
        let nbt = level.entities[0].4.clone().unwrap();
        let axe = nbt.get_compound("equipment").and_then(|e| e.get_compound("mainhand")).expect("axe");
        assert_eq!(axe.get_str("id"), Some("minecraft:iron_axe"));
        let mut reference = RandomSource::create(22);
        reference.next_double();
        reference.next_double();
        reference.next_float();
        reference.next_float();
        assert_eq!(level.random.next_int(), reference.next_int());
    }
}
