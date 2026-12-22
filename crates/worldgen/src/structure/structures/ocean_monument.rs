//! `OceanMonumentStructure`
//! (78 lines) and `OceanMonumentPieces` (1988 lines): the ocean monument —
//! the 5×5×3 room graph with its seven room fitters, the entry / core /
//! simple / double-Z / double-X / double-Y / double-XY / double-YZ / wing /
//! penthouse rooms, and the `MonumentBuilding` shell that hollows itself out
//! of the ocean, floods the result with water and sinks its seven pillars.
//!
//! The building differs from every other piece-based structure in this crate:
//! vanilla keeps its rooms in a plain `childPieces` list and runs their
//! `postProcess` from its own, so the rooms never enter the
//! `PiecesContainer` (a monument start holds exactly one piece). The port
//! mirrors that with a module-private [`MonumentPiece`] trait; a room's
//! `post_process` receives the building's room graph (vanilla reaches it
//! through the `RoomDefinition` references the room holds), the level, the
//! generator (the port's `StructureLevel` has no `getSeaLevel()`, so pieces
//! read `ChunkGeneratorAccess::sea_level`), the shared random and the chunk
//! box. `structureManager`, `chunkPos` and `referencePos` are unused by every
//! room and are dropped.
//!
//! The room graph is a cyclic object graph in vanilla (a `RoomDefinition[75]`
//! plus index-1001/1002/1003 rooms whose `connections` are object references);
//! the port keeps the rooms in one arena and stores `connections` as arena
//! indices, `None` standing in for Java's `null`. Every read vanilla makes of
//! a room (`index`, `hasOpening`, `connections == null`, `claimed`,
//! `scanIndex`, `countOpenings`) is an exact index lookup.
//!
//! `MonumentBuilding`'s constructor draws RNG in vanilla's exact order:
//! `generateRoomGraph` (the core-room `nextInt(4)`, the shuffled `roomDefs`,
//! one `nextInt(6)` per opening attempt), one `nextInt(3)` per simple room in
//! fitting order, then `nextInt()` for the two wing rooms — the left wing gets
//! the pre-increment value (`OceanMonumentPieces`).

use std::cmp;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, WorldgenRandom};
use serde_json::Value;

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;
use crate::random_state::RandomState;
use crate::structure::piece::{
    block, fill_column_down, generate_box, make_bounding_box, piece_get_block, piece_place_block,
    piece_world_pos, piece_world_x, piece_world_y, piece_world_z, Direction, PieceState,
    StructurePiece,
};
use crate::structure::{
    on_top_of_chunk_center, BoundingBox, ChunkGeneratorAccess, GenerationContext, GenerationStub,
    HeightmapType, PiecesContainer, StructureBehavior, StructureLevel, StructurePiecesBuilder,
};

/// `MonumentBuilding.BIOME_RANGE_CHECK` (`OceanMonumentPieces`): the
/// block radius of the biome check, also written as the literal `29` in
/// `OceanMonumentStructure.findGenerationPoint` (`OceanMonumentStructure`).
const BIOME_RANGE_CHECK: i32 = 29;

/// The biome tag the monument requires around its centre
/// (`BiomeTags.REQUIRED_OCEAN_MONUMENT_SURROUNDING`, `BiomeTags`) and
/// its registry (`TagKey.create(Registries.BIOME, ...)`).
const BIOME_TAG_REGISTRY: &str = "minecraft:worldgen/biome";
const REQUIRED_OCEAN_MONUMENT_SURROUNDING: &str = "minecraft:required_ocean_monument_surrounding";

// ---------------------------------------------------------------------------
// Block palette (`OceanMonumentPieces.OceanMonumentPiece` statics,
// `OceanMonumentPieces`)
// ---------------------------------------------------------------------------

/// `BASE_GRAY` (`OceanMonumentPieces`).
fn base_gray() -> BlockState {
    block("minecraft:prismarine").default_state()
}

/// `BASE_LIGHT` (`OceanMonumentPieces`).
fn base_light() -> BlockState {
    block("minecraft:prismarine_bricks").default_state()
}

/// `BASE_BLACK` (`OceanMonumentPieces`).
fn base_black() -> BlockState {
    block("minecraft:dark_prismarine").default_state()
}

/// `DOT_DECO_DATA` (`OceanMonumentPieces`) — `BASE_LIGHT`.
fn dot_deco_data() -> BlockState {
    base_light()
}

/// `LAMP_BLOCK` (`OceanMonumentPieces`).
fn lamp_block() -> BlockState {
    block("minecraft:sea_lantern").default_state()
}

/// `FILL_BLOCK` (`OceanMonumentPieces`).
fn fill_block() -> BlockState {
    block("minecraft:water").default_state()
}

/// `OceanMonumentPiece.FILL_KEEP` (`OceanMonumentPieces`): the
/// blocks the water fill leaves alone (`ImmutableSet.of(ICE, PACKED_ICE,
/// BLUE_ICE, WATER)` — `Set<Block>` identity, so a block comparison).
fn fill_keep(state: BlockState) -> bool {
    let state_block = state.block();
    state_block == block("minecraft:ice")
        || state_block == block("minecraft:packed_ice")
        || state_block == block("minecraft:blue_ice")
        || state_block == block("minecraft:water")
}

// ---------------------------------------------------------------------------
// Room graph
// ---------------------------------------------------------------------------

/// `OceanMonumentPiece.GRID_SIZE` (`OceanMonumentPieces`).
const GRID_SIZE: usize = 75;

/// `OceanMonumentPiece.getRoomIndex` (`OceanMonumentPieces`).
const fn get_room_index(room_x: i32, room_y: i32, room_z: i32) -> i32 {
    room_y * 25 + room_z * 5 + room_x
}

/// `OceanMonumentPiece.GRIDROOM_SOURCE_INDEX` (`OceanMonumentPieces`).
const GRIDROOM_SOURCE_INDEX: usize = get_room_index(2, 0, 0) as usize;
/// `GRIDROOM_TOP_CONNECT_INDEX` (`OceanMonumentPieces`).
const GRIDROOM_TOP_CONNECT_INDEX: usize = get_room_index(2, 2, 0) as usize;
/// `GRIDROOM_LEFTWING_CONNECT_INDEX` (`OceanMonumentPieces`).
const GRIDROOM_LEFTWING_CONNECT_INDEX: usize = get_room_index(0, 1, 0) as usize;
/// `GRIDROOM_RIGHTWING_CONNECT_INDEX` (`OceanMonumentPieces`).
const GRIDROOM_RIGHTWING_CONNECT_INDEX: usize = get_room_index(4, 1, 0) as usize;

/// `Direction.get3DDataValue()` as an array index.
#[inline]
fn dir_i(direction: Direction) -> usize {
    direction.get_3d_data_value() as usize
}

/// `OceanMonumentPieces.RoomDefinition` (`OceanMonumentPieces`).
struct RoomDefinition {
    /// `index` (`OceanMonumentPieces`): `getRoomIndex(x, y, z)` for
    /// grid rooms, `1001`/`1002`/`1003` for the wing and penthouse rooms.
    index: i32,
    /// `connections` (`OceanMonumentPieces`), arena indices.
    connections: [Option<usize>; 6],
    /// `hasOpening` (`OceanMonumentPieces`).
    has_opening: [bool; 6],
    /// `claimed` (`OceanMonumentPieces`).
    claimed: bool,
    /// `isSource` (`OceanMonumentPieces`).
    is_source: bool,
    /// `scanIndex` (`OceanMonumentPieces`).
    scan_index: i32,
}

impl RoomDefinition {
    /// `new RoomDefinition(roomIndex)` (`OceanMonumentPieces`).
    fn new(index: i32) -> Self {
        Self {
            index,
            connections: [None; 6],
            has_opening: [false; 6],
            claimed: false,
            is_source: false,
            scan_index: 0,
        }
    }

    /// `RoomDefinition.isSpecial` (`OceanMonumentPieces`).
    fn is_special(&self) -> bool {
        self.index >= 75
    }

    /// `RoomDefinition.countOpenings` (`OceanMonumentPieces`).
    fn count_openings(&self) -> i32 {
        self.has_opening.iter().filter(|open| **open).count() as i32
    }
}

/// `RoomDefinition.setConnection` (`OceanMonumentPieces`): both
/// sides of the connection are written.
fn set_connection(rooms: &mut [RoomDefinition], from: usize, direction: Direction, to: usize) {
    rooms[from].connections[dir_i(direction)] = Some(to);
    rooms[to].connections[dir_i(direction.opposite())] = Some(from);
}

/// `RoomDefinition.updateOpenings` (`OceanMonumentPieces`).
fn update_openings(room: &mut RoomDefinition) {
    for i in 0..6 {
        room.has_opening[i] = room.connections[i].is_some();
    }
}

/// `RoomDefinition.findSource` (`OceanMonumentPieces`): the
/// flood fill the open/close pass uses to keep every room reachable from the
/// source room.
fn find_source(rooms: &mut [RoomDefinition], room: usize, scan_index: i32) -> bool {
    if rooms[room].is_source {
        return true;
    }
    rooms[room].scan_index = scan_index;
    for i in 0..6 {
        if let Some(next) = rooms[room].connections[i] {
            if rooms[room].has_opening[i]
                && rooms[next].scan_index != scan_index
                && find_source(rooms, next, scan_index)
            {
                return true;
            }
        }
    }
    false
}

/// A room's connection in `direction`; the caller has already established the
/// opening (`hasOpening[i]` is exactly `connections[i] != null` in vanilla).
fn conn(rooms: &[RoomDefinition], room: usize, direction: Direction) -> usize {
    rooms[room].connections[dir_i(direction)].expect("opening implies a connection")
}

/// A room's `hasOpening` in `direction`.
fn opening(rooms: &[RoomDefinition], room: usize, direction: Direction) -> bool {
    rooms[room].has_opening[dir_i(direction)]
}

/// `Util.shuffle` (`Util`) as `generateRoomGraph` uses it
/// (`OceanMonumentPieces`).
fn java_shuffle<T>(list: &mut [T], random: &mut WorldgenRandom) {
    let size = list.len();
    let mut i = size;
    while i > 1 {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
}

/// The result of `generateRoomGraph`: the room arena plus the `sourceRoom` and
/// `coreRoom` fields the constructor reads off the building.
struct RoomGraph {
    rooms: Vec<RoomDefinition>,
    source: usize,
    core: usize,
}

/// `OceanMonumentPiece.makeBoundingBox(Direction, RoomDefinition, w, h, d)`
/// (`OceanMonumentPieces`).
fn room_bounding_box(
    orientation: Direction,
    room_index: i32,
    room_width: i32,
    room_height: i32,
    room_depth: i32,
) -> BoundingBox {
    let room_x = room_index % 5;
    let room_z = room_index / 5 % 5;
    let room_y = room_index / 25;
    let mut bounding_box =
        make_bounding_box(0, 0, 0, orientation, room_width * 8, room_height * 4, room_depth * 8);
    match orientation {
        Direction::North => {
            bounding_box.move_by(room_x * 8, room_y * 4, -(room_z + room_depth) * 8 + 1)
        }
        Direction::South => bounding_box.move_by(room_x * 8, room_y * 4, room_z * 8),
        Direction::West => bounding_box.move_by(
            -(room_z + room_depth) * 8 + 1,
            room_y * 4,
            room_x * 8,
        ),
        // `EAST` and the `default` arm (`OceanMonumentPieces`).
        _ => bounding_box.move_by(room_z * 8, room_y * 4, room_x * 8),
    }
    bounding_box
}

/// The room pieces' constructor state (`OceanMonumentPiece(type, genDepth,
/// orientation, roomDefinition, w, h, d)`, `OceanMonumentPieces`):
/// every room piece is created with `genDepth = 1`.
fn room_piece_state(
    orientation: Direction,
    room_index: i32,
    room_width: i32,
    room_height: i32,
    room_depth: i32,
) -> PieceState {
    PieceState::new(
        1,
        room_bounding_box(orientation, room_index, room_width, room_height, room_depth),
    )
    .with_orientation(Some(orientation))
}

// ---------------------------------------------------------------------------
// Child pieces
// ---------------------------------------------------------------------------

/// One of `MonumentBuilding`'s rooms. Vanilla's rooms are `StructurePiece`s
/// held in the building's plain `childPieces` list — they never enter the
/// `PiecesContainer` — and only `postProcess` is ever called on them (from the
/// building's own `postProcess`), so the trait drops the rest of
/// `StructurePiece`.
trait MonumentPiece: Send {
    fn state(&self) -> &PieceState;
    fn state_mut(&mut self) -> &mut PieceState;

    /// `OceanMonumentPiece.postProcess` of the room.
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    );

    /// `StructurePiece.getBoundingBox` (`StructurePiece`).
    fn bounding_box(&self) -> &BoundingBox {
        &self.state().bounding_box
    }

    /// `StructurePiece.move` (`StructurePiece`): the building
    /// moves every child by `getWorldPos(9, 0, 22)` after creating them
    /// (`OceanMonumentPieces`).
    fn move_bounding_box(&mut self, dx: i32, dy: i32, dz: i32) {
        self.state_mut().bounding_box.move_by(dx, dy, dz);
    }
}

/// Every `OceanMonumentPieces` `generateBox` call passes the same block as
/// `edgeBlock` and `fillBlock` with `skipAir = false`; this shim keeps the
/// transcription line-for-line.
#[allow(clippy::too_many_arguments)]
fn fill_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    block_state: BlockState,
) {
    generate_box(
        state, level, chunk_bb, x0, y0, z0, x1, y1, z1, block_state, block_state, false,
    );
}

/// `StructurePiece.placeBlock` (`StructurePiece`) for an ocean
/// monument piece — `OceanMonumentPiece` does not override `canBeReplaced`.
fn place(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    block_state: BlockState,
    x: i32,
    y: i32,
    z: i32,
) {
    piece_place_block(state, level, block_state, x, y, z, chunk_bb);
}

/// `OceanMonumentPiece.generateWaterBox` (`OceanMonumentPieces`).
///
/// `sea_level` is vanilla's `level.getSeaLevel()`; the port's `StructureLevel`
/// has no sea level, so callers pass `ChunkGeneratorAccess::sea_level`.
#[allow(clippy::too_many_arguments)]
fn water_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    sea_level: i32,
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
                let block_state = piece_get_block(state, level, x, y, z, chunk_bb);
                if !fill_keep(block_state) {
                    if piece_world_y(state, y) >= sea_level && block_state != fill_block() {
                        place(state, level, chunk_bb, BlockState::AIR, x, y, z);
                    } else {
                        place(state, level, chunk_bb, fill_block(), x, y, z);
                    }
                }
            }
        }
    }
}

/// `OceanMonumentPiece.generateDefaultFloor` (`OceanMonumentPieces`).
fn generate_default_floor(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x_off: i32,
    z_off: i32,
    down_opening: bool,
) {
    if down_opening {
        fill_box(state, level, chunk_bb, x_off, 0, z_off, x_off + 2, 0, z_off + 7, base_gray());
        fill_box(state, level, chunk_bb, x_off + 5, 0, z_off, x_off + 7, 0, z_off + 7, base_gray());
        fill_box(state, level, chunk_bb, x_off + 3, 0, z_off, x_off + 4, 0, z_off + 2, base_gray());
        fill_box(state, level, chunk_bb, x_off + 3, 0, z_off + 5, x_off + 4, 0, z_off + 7, base_gray());
        fill_box(state, level, chunk_bb, x_off + 3, 0, z_off + 2, x_off + 4, 0, z_off + 2, base_light());
        fill_box(state, level, chunk_bb, x_off + 3, 0, z_off + 5, x_off + 4, 0, z_off + 5, base_light());
        fill_box(state, level, chunk_bb, x_off + 2, 0, z_off + 3, x_off + 2, 0, z_off + 4, base_light());
        fill_box(state, level, chunk_bb, x_off + 5, 0, z_off + 3, x_off + 5, 0, z_off + 4, base_light());
    } else {
        fill_box(state, level, chunk_bb, x_off, 0, z_off, x_off + 7, 0, z_off + 7, base_gray());
    }
}

/// `OceanMonumentPiece.generateBoxOnFillOnly` (`OceanMonumentPieces`).
#[allow(clippy::too_many_arguments)]
fn generate_box_on_fill_only(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    target_block: BlockState,
) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            for z in z0..=z1 {
                if piece_get_block(state, level, x, y, z, chunk_bb) == fill_block() {
                    place(state, level, chunk_bb, target_block, x, y, z);
                }
            }
        }
    }
}

/// `OceanMonumentPiece.chunkIntersects` (`OceanMonumentPieces`).
fn chunk_intersects(state: &PieceState, chunk_bb: &BoundingBox, x0: i32, z0: i32, x1: i32, z1: i32) -> bool {
    let wx0 = piece_world_x(state, x0, z0);
    let wz0 = piece_world_z(state, x0, z0);
    let wx1 = piece_world_x(state, x1, z1);
    let wz1 = piece_world_z(state, x1, z1);
    chunk_bb.intersects_xz(wx0.min(wx1), wz0.min(wz1), wx0.max(wx1), wz0.max(wz1))
}

/// `OceanMonumentPiece.spawnElder` (`OceanMonumentPieces`).
///
/// Vanilla heals the guardian to its max health and runs `finalizeSpawn`
/// (`OceanMonumentPieces`); neither reaches the structure
/// output in this port — the entity is added at the snapped position with a
/// max health that is the spawn default, exactly like every other structure
/// spawn in this crate.
fn spawn_elder(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x: i32,
    y: i32,
    z: i32,
) {
    let pos = piece_world_pos(state, x, y, z);
    if chunk_bb.is_inside_pos(pos) {
        level.add_fresh_entity(
            "minecraft:elder_guardian",
            pos.x as f64 + 0.5,
            pos.y as f64,
            pos.z as f64 + 0.5,
            None,
        );
    }
}

// ---------------------------------------------------------------------------
// Room fitters (`OceanMonumentPieces.MonumentRoomFitter`,
// `OceanMonumentPieces`)
// ---------------------------------------------------------------------------

/// The seven fitters, in the order `MonumentBuilding` tries them
/// (`OceanMonumentPieces`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fitter {
    /// `FitDoubleXYRoom` (`OceanMonumentPieces`).
    DoubleXY,
    /// `FitDoubleYZRoom` (`OceanMonumentPieces`).
    DoubleYZ,
    /// `FitDoubleZRoom` (`OceanMonumentPieces`).
    DoubleZ,
    /// `FitDoubleXRoom` (`OceanMonumentPieces`).
    DoubleX,
    /// `FitDoubleYRoom` (`OceanMonumentPieces`).
    DoubleY,
    /// `FitSimpleTopRoom` (`OceanMonumentPieces`).
    SimpleTop,
    /// `FitSimpleRoom` (`OceanMonumentPieces`).
    Simple,
}

/// `OceanMonumentPieces`.
const FITTERS: [Fitter; 7] = [
    Fitter::DoubleXY,
    Fitter::DoubleYZ,
    Fitter::DoubleZ,
    Fitter::DoubleX,
    Fitter::DoubleY,
    Fitter::SimpleTop,
    Fitter::Simple,
];

impl Fitter {
    /// `fits` of each fitter (`OceanMonumentPieces`).
    fn fits(self, rooms: &[RoomDefinition], room: usize) -> bool {
        match self {
            // `FitDoubleXRoom.fits` (`OceanMonumentPieces`).
            Fitter::DoubleX => {
                opening(rooms, room, Direction::East)
                    && !rooms[conn(rooms, room, Direction::East)].claimed
            }
            // `FitDoubleXYRoom.fits` (`OceanMonumentPieces`).
            Fitter::DoubleXY => {
                if opening(rooms, room, Direction::East)
                    && !rooms[conn(rooms, room, Direction::East)].claimed
                    && opening(rooms, room, Direction::Up)
                    && !rooms[conn(rooms, room, Direction::Up)].claimed
                {
                    let east = conn(rooms, room, Direction::East);
                    opening(rooms, east, Direction::Up)
                        && !rooms[conn(rooms, east, Direction::Up)].claimed
                } else {
                    false
                }
            }
            // `FitDoubleYRoom.fits` (`OceanMonumentPieces`).
            Fitter::DoubleY => {
                opening(rooms, room, Direction::Up)
                    && !rooms[conn(rooms, room, Direction::Up)].claimed
            }
            // `FitDoubleYZRoom.fits` (`OceanMonumentPieces`).
            Fitter::DoubleYZ => {
                if opening(rooms, room, Direction::North)
                    && !rooms[conn(rooms, room, Direction::North)].claimed
                    && opening(rooms, room, Direction::Up)
                    && !rooms[conn(rooms, room, Direction::Up)].claimed
                {
                    let north = conn(rooms, room, Direction::North);
                    opening(rooms, north, Direction::Up)
                        && !rooms[conn(rooms, north, Direction::Up)].claimed
                } else {
                    false
                }
            }
            // `FitDoubleZRoom.fits` (`OceanMonumentPieces`).
            Fitter::DoubleZ => {
                opening(rooms, room, Direction::North)
                    && !rooms[conn(rooms, room, Direction::North)].claimed
            }
            // `FitSimpleRoom.fits` (`OceanMonumentPieces`).
            Fitter::Simple => true,
            // `FitSimpleTopRoom.fits` (`OceanMonumentPieces`).
            Fitter::SimpleTop => {
                !opening(rooms, room, Direction::West)
                    && !opening(rooms, room, Direction::East)
                    && !opening(rooms, room, Direction::North)
                    && !opening(rooms, room, Direction::South)
                    && !opening(rooms, room, Direction::Up)
            }
        }
    }

    /// `MonumentRoomFitter.create` — the `fits` body's sibling in each fitter
    /// (`OceanMonumentPieces`): claims the rooms the piece spans
    /// and builds the piece. `FitSimpleRoom.create` draws the room's
    /// `mainDesign` here (`OceanMonumentPieces`), which is why the
    /// constructor loop's RNG order is the fitting order.
    fn create(
        self,
        graph: &mut RoomGraph,
        orientation: Direction,
        room: usize,
        random: &mut WorldgenRandom,
    ) -> Box<dyn MonumentPiece> {
        match self {
            // `FitDoubleXYRoom.create` (`OceanMonumentPieces`).
            Fitter::DoubleXY => {
                let east = conn(&graph.rooms, room, Direction::East);
                let up = conn(&graph.rooms, room, Direction::Up);
                let east_up = conn(&graph.rooms, east, Direction::Up);
                graph.rooms[room].claimed = true;
                graph.rooms[east].claimed = true;
                graph.rooms[up].claimed = true;
                graph.rooms[east_up].claimed = true;
                Box::new(DoubleXYRoom::new(orientation, graph, room))
            }
            // `FitDoubleYZRoom.create` (`OceanMonumentPieces`).
            Fitter::DoubleYZ => {
                let north = conn(&graph.rooms, room, Direction::North);
                let up = conn(&graph.rooms, room, Direction::Up);
                let north_up = conn(&graph.rooms, north, Direction::Up);
                graph.rooms[room].claimed = true;
                graph.rooms[north].claimed = true;
                graph.rooms[up].claimed = true;
                graph.rooms[north_up].claimed = true;
                Box::new(DoubleYZRoom::new(orientation, graph, room))
            }
            // `FitDoubleZRoom.create` (`OceanMonumentPieces`).
            Fitter::DoubleZ => {
                let mut source = room;
                if !opening(&graph.rooms, room, Direction::North)
                    || graph.rooms[conn(&graph.rooms, room, Direction::North)].claimed
                {
                    source = conn(&graph.rooms, room, Direction::South);
                }
                let north = conn(&graph.rooms, source, Direction::North);
                graph.rooms[source].claimed = true;
                graph.rooms[north].claimed = true;
                Box::new(DoubleZRoom::new(orientation, graph, source))
            }
            // `FitDoubleXRoom.create` (`OceanMonumentPieces`).
            Fitter::DoubleX => {
                let east = conn(&graph.rooms, room, Direction::East);
                graph.rooms[room].claimed = true;
                graph.rooms[east].claimed = true;
                Box::new(DoubleXRoom::new(orientation, graph, room))
            }
            // `FitDoubleYRoom.create` (`OceanMonumentPieces`).
            Fitter::DoubleY => {
                let up = conn(&graph.rooms, room, Direction::Up);
                graph.rooms[room].claimed = true;
                graph.rooms[up].claimed = true;
                Box::new(DoubleYRoom::new(orientation, graph, room))
            }
            // `FitSimpleTopRoom.create` (`OceanMonumentPieces`).
            Fitter::SimpleTop => {
                graph.rooms[room].claimed = true;
                Box::new(SimpleTopRoom::new(orientation, graph, room))
            }
            // `FitSimpleRoom.create` (`OceanMonumentPieces`).
            Fitter::Simple => {
                graph.rooms[room].claimed = true;
                Box::new(SimpleRoom::new(orientation, graph, room, random))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Room graph generation
// ---------------------------------------------------------------------------

/// `MonumentBuilding.generateRoomGraph` (`OceanMonumentPieces`):
/// builds the 5×5×3 room grid, wires the connections, picks the source and
/// core rooms, then runs the open/close pass. Returns the arena plus
/// `roomDefs` — the shuffled grid rooms followed by the roof, left-wing and
/// right-wing rooms — in exactly the order the constructor iterates it.
fn generate_room_graph(random: &mut WorldgenRandom) -> (RoomGraph, Vec<usize>) {
    let mut rooms: Vec<RoomDefinition> = Vec::new();
    let mut grid: [Option<usize>; GRID_SIZE] = [None; GRID_SIZE];

    // `OceanMonumentPieces`: the 5×4 floor, the 5×4 upper floor
    // and the 3×2 top slice.
    for x in 0..5 {
        for z in 0..4 {
            let pos = get_room_index(x, 0, z) as usize;
            grid[pos] = Some(rooms.len());
            rooms.push(RoomDefinition::new(pos as i32));
        }
    }
    for x in 0..5 {
        for z in 0..4 {
            let pos = get_room_index(x, 1, z) as usize;
            grid[pos] = Some(rooms.len());
            rooms.push(RoomDefinition::new(pos as i32));
        }
    }
    for x in 1..4 {
        for z in 0..2 {
            let pos = get_room_index(x, 2, z) as usize;
            grid[pos] = Some(rooms.len());
            rooms.push(RoomDefinition::new(pos as i32));
        }
    }

    let source = grid[GRIDROOM_SOURCE_INDEX].expect("source room is in the grid");

    // `OceanMonumentPieces`: connect every room to its grid
    // neighbours (the `neighZ == z` test decides which side owns the
    // direction; `setConnection` writes both sides either way).
    for x in 0..5 {
        for z in 0..5 {
            for y in 0..3 {
                let pos = get_room_index(x, y, z) as usize;
                let Some(room) = grid[pos] else {
                    continue;
                };
                for direction in Direction::VALUES {
                    let (step_x, step_y, step_z) = direction.step();
                    let (neigh_x, neigh_y, neigh_z) = (x + step_x, y + step_y, z + step_z);
                    if neigh_x >= 0
                        && neigh_x < 5
                        && neigh_z >= 0
                        && neigh_z < 5
                        && neigh_y >= 0
                        && neigh_y < 3
                    {
                        let neigh_pos = get_room_index(neigh_x, neigh_y, neigh_z) as usize;
                        if let Some(neighbour) = grid[neigh_pos] {
                            if neigh_z == z {
                                set_connection(&mut rooms, room, direction, neighbour);
                            } else {
                                set_connection(&mut rooms, room, direction.opposite(), neighbour);
                            }
                        }
                    }
                }
            }
        }
    }

    // `OceanMonumentPieces`: the roof and the two wing rooms.
    let roof_room = rooms.len();
    rooms.push(RoomDefinition::new(1003));
    let left_wing = rooms.len();
    rooms.push(RoomDefinition::new(1001));
    let right_wing = rooms.len();
    rooms.push(RoomDefinition::new(1002));
    set_connection(
        &mut rooms,
        grid[GRIDROOM_TOP_CONNECT_INDEX].expect("top connect room is in the grid"),
        Direction::Up,
        roof_room,
    );
    set_connection(
        &mut rooms,
        grid[GRIDROOM_LEFTWING_CONNECT_INDEX].expect("left-wing connect room is in the grid"),
        Direction::South,
        left_wing,
    );
    set_connection(
        &mut rooms,
        grid[GRIDROOM_RIGHTWING_CONNECT_INDEX].expect("right-wing connect room is in the grid"),
        Direction::South,
        right_wing,
    );
    rooms[roof_room].claimed = true;
    rooms[left_wing].claimed = true;
    rooms[right_wing].claimed = true;
    rooms[source].is_source = true;
    let core = grid[get_room_index(random.next_int_bound(4), 0, 2) as usize]
        .expect("core room is in the grid");
    rooms[core].claimed = true;

    // `OceanMonumentPieces`: the core room claims its east, north
    // and up neighbours plus every combination the double rooms span.
    let core_east = conn(&rooms, core, Direction::East);
    let core_north = conn(&rooms, core, Direction::North);
    let core_up = conn(&rooms, core, Direction::Up);
    let east_north = conn(&rooms, core_east, Direction::North);
    let east_up = conn(&rooms, core_east, Direction::Up);
    let north_up = conn(&rooms, core_north, Direction::Up);
    let east_north_up = conn(&rooms, east_north, Direction::Up);
    rooms[core_east].claimed = true;
    rooms[core_north].claimed = true;
    rooms[east_north].claimed = true;
    rooms[core_up].claimed = true;
    rooms[east_up].claimed = true;
    rooms[north_up].claimed = true;
    rooms[east_north_up].claimed = true;

    // `OceanMonumentPieces`: `roomDefs` in grid order, then the
    // roof room's openings.
    let mut room_defs: Vec<usize> = Vec::new();
    for pos in 0..GRID_SIZE {
        if let Some(room) = grid[pos] {
            update_openings(&mut rooms[room]);
            room_defs.push(room);
        }
    }
    update_openings(&mut rooms[roof_room]);

    java_shuffle(&mut room_defs, random);

    // `OceanMonumentPieces`: close up to two connections per room,
    // keeping every room reachable from the source (`findSource`).
    let mut scan_index = 1;
    for i in 0..room_defs.len() {
        let room = room_defs[i];
        let mut close_count = 0;
        let mut attempt_count = 0;
        while close_count < 2 && attempt_count < 5 {
            attempt_count += 1;
            let f = random.next_int_bound(6) as usize;
            if rooms[room].has_opening[f] {
                let other = rooms[room].connections[f].expect("opening implies a connection");
                let opposite = Direction::from_3d_data_value(f as i32).opposite().get_3d_data_value()
                    as usize;
                rooms[room].has_opening[f] = false;
                rooms[other].has_opening[opposite] = false;
                // `definition.findSource(scanIndex++) && definition.connections[f]
                // .findSource(scanIndex++)` (`OceanMonumentPieces`): the
                // second increment only happens when the first call returns true.
                let first = find_source(&mut rooms, room, scan_index);
                scan_index += 1;
                let mut second = false;
                if first {
                    second = find_source(&mut rooms, other, scan_index);
                    scan_index += 1;
                }
                if second {
                    close_count += 1;
                } else {
                    rooms[room].has_opening[f] = true;
                    rooms[other].has_opening[opposite] = true;
                }
            }
        }
    }

    room_defs.push(roof_room);
    room_defs.push(left_wing);
    room_defs.push(right_wing);
    (RoomGraph { rooms, source, core }, room_defs)
}

/// `BiomeSource.getBiomesWithin` (`BiomeSource`): the distinct
/// biomes in the `r`-block cube around `(x, y, z)`, sampled at quart
/// resolution (`QuartPos.fromBlock(v) = v >> 2`, which is floor division for
/// negative blocks).
fn get_biomes_within(
    source: &BiomeSource,
    sampler: &Sampler,
    x: i32,
    y: i32,
    z: i32,
    r: i32,
) -> Vec<u16> {
    let x0 = (x - r) >> 2;
    let y0 = (y - r) >> 2;
    let z0 = (z - r) >> 2;
    let x1 = (x + r) >> 2;
    let y1 = (y + r) >> 2;
    let z1 = (z + r) >> 2;
    let w = x1 - x0 + 1;
    let d = y1 - y0 + 1;
    let h = z1 - z0 + 1;
    // Vanilla collects into a `Set<Holder<Biome>>`; only membership matters,
    // so the port keeps insertion order and drops duplicates.
    let mut biomes: Vec<u16> = Vec::new();
    for row in 0..h {
        for column in 0..w {
            for depth in 0..d {
                let noise_x = x0 + column;
                let noise_y = y0 + depth;
                let noise_z = z0 + row;
                let biome = source.get_noise_biome(noise_x, noise_y, noise_z, sampler);
                if !biomes.contains(&biome) {
                    biomes.push(biome);
                }
            }
        }
    }
    biomes
}

// ---------------------------------------------------------------------------
// The rooms
// ---------------------------------------------------------------------------

/// `OceanMonumentPieces.OceanMonumentEntryRoom` (`OceanMonumentPieces`).
struct EntryRoom {
    state: PieceState,
    room: usize,
}

impl EntryRoom {
    /// `OceanMonumentEntryRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(1, 1, 1)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 1, 1),
            room,
        }
    }
}

impl MonumentPiece for EntryRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentEntryRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        fill_box(state, level, chunk_bb, 0, 3, 0, 2, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 5, 3, 0, 7, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 2, 0, 1, 2, 7, base_light());
        fill_box(state, level, chunk_bb, 6, 2, 0, 7, 2, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 1, 0, 0, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 7, 1, 0, 7, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 1, 7, 7, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 0, 2, 3, 0, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 0, 6, 3, 0, base_light());
        if opening(graph, self.room, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 7, 4, 2, 7);
        }
        if opening(graph, self.room, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 1, 2, 4);
        }
        if opening(graph, self.room, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 6, 1, 3, 7, 2, 4);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentCoreRoom` (`OceanMonumentPieces`).
struct CoreRoom {
    state: PieceState,
}

impl CoreRoom {
    /// `OceanMonumentCoreRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(2, 2, 2)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 2, 2, 2),
        }
    }
}

impl MonumentPiece for CoreRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentCoreRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        _graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        generate_box_on_fill_only(state, level, chunk_bb, 1, 8, 0, 14, 8, 14, base_gray());
        let mut block_state = base_light();
        fill_box(state, level, chunk_bb, 0, 7, 0, 0, 7, 15, block_state);
        fill_box(state, level, chunk_bb, 15, 7, 0, 15, 7, 15, block_state);
        fill_box(state, level, chunk_bb, 1, 7, 0, 15, 7, 0, block_state);
        fill_box(state, level, chunk_bb, 1, 7, 15, 14, 7, 15, block_state);

        for yx in 1..=6 {
            block_state = base_light();
            if yx == 2 || yx == 6 {
                block_state = base_gray();
            }

            let mut x = 0;
            while x <= 15 {
                fill_box(state, level, chunk_bb, x, yx, 0, x, yx, 1, block_state);
                fill_box(state, level, chunk_bb, x, yx, 6, x, yx, 9, block_state);
                fill_box(state, level, chunk_bb, x, yx, 14, x, yx, 15, block_state);
                x += 15;
            }

            fill_box(state, level, chunk_bb, 1, yx, 0, 1, yx, 0, block_state);
            fill_box(state, level, chunk_bb, 6, yx, 0, 9, yx, 0, block_state);
            fill_box(state, level, chunk_bb, 14, yx, 0, 14, yx, 0, block_state);
            fill_box(state, level, chunk_bb, 1, yx, 15, 14, yx, 15, block_state);
        }

        fill_box(state, level, chunk_bb, 6, 3, 6, 9, 6, 9, base_black());
        let gold_block_state = block("minecraft:gold_block").default_state();
        fill_box(state, level, chunk_bb, 7, 4, 7, 8, 5, 8, gold_block_state);

        let mut lamp_y = 3;
        while lamp_y <= 6 {
            let mut lamp_x = 6;
            while lamp_x <= 9 {
                place(state, level, chunk_bb, lamp_block(), lamp_x, lamp_y, 6);
                place(state, level, chunk_bb, lamp_block(), lamp_x, lamp_y, 9);
                lamp_x += 3;
            }
            lamp_y += 3;
        }

        fill_box(state, level, chunk_bb, 5, 1, 6, 5, 2, 6, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 9, 5, 2, 9, base_light());
        fill_box(state, level, chunk_bb, 10, 1, 6, 10, 2, 6, base_light());
        fill_box(state, level, chunk_bb, 10, 1, 9, 10, 2, 9, base_light());
        fill_box(state, level, chunk_bb, 6, 1, 5, 6, 2, 5, base_light());
        fill_box(state, level, chunk_bb, 9, 1, 5, 9, 2, 5, base_light());
        fill_box(state, level, chunk_bb, 6, 1, 10, 6, 2, 10, base_light());
        fill_box(state, level, chunk_bb, 9, 1, 10, 9, 2, 10, base_light());
        fill_box(state, level, chunk_bb, 5, 2, 5, 5, 6, 5, base_light());
        fill_box(state, level, chunk_bb, 5, 2, 10, 5, 6, 10, base_light());
        fill_box(state, level, chunk_bb, 10, 2, 5, 10, 6, 5, base_light());
        fill_box(state, level, chunk_bb, 10, 2, 10, 10, 6, 10, base_light());
        fill_box(state, level, chunk_bb, 5, 7, 1, 5, 7, 6, base_light());
        fill_box(state, level, chunk_bb, 10, 7, 1, 10, 7, 6, base_light());
        fill_box(state, level, chunk_bb, 5, 7, 9, 5, 7, 14, base_light());
        fill_box(state, level, chunk_bb, 10, 7, 9, 10, 7, 14, base_light());
        fill_box(state, level, chunk_bb, 1, 7, 5, 6, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 1, 7, 10, 6, 7, 10, base_light());
        fill_box(state, level, chunk_bb, 9, 7, 5, 14, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 9, 7, 10, 14, 7, 10, base_light());
        fill_box(state, level, chunk_bb, 2, 1, 2, 2, 1, 3, base_light());
        fill_box(state, level, chunk_bb, 3, 1, 2, 3, 1, 2, base_light());
        fill_box(state, level, chunk_bb, 13, 1, 2, 13, 1, 3, base_light());
        fill_box(state, level, chunk_bb, 12, 1, 2, 12, 1, 2, base_light());
        fill_box(state, level, chunk_bb, 2, 1, 12, 2, 1, 13, base_light());
        fill_box(state, level, chunk_bb, 3, 1, 13, 3, 1, 13, base_light());
        fill_box(state, level, chunk_bb, 13, 1, 12, 13, 1, 13, base_light());
        fill_box(state, level, chunk_bb, 12, 1, 13, 12, 1, 13, base_light());
    }
}

/// `OceanMonumentPieces.OceanMonumentDoubleXRoom` (`OceanMonumentPieces`).
struct DoubleXRoom {
    state: PieceState,
    room: usize,
}

impl DoubleXRoom {
    /// `OceanMonumentDoubleXRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(2, 1, 1)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 2, 1, 1),
            room,
        }
    }
}

impl MonumentPiece for DoubleXRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentDoubleXRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let east = conn(graph, self.room, Direction::East);
        let west = self.room;
        if graph[self.room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                8,
                0,
                opening(graph, east, Direction::Down),
            );
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, west, Direction::Down),
            );
        }

        if graph[west].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 4, 1, 7, 4, 6, base_gray());
        }

        if graph[east].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 8, 4, 1, 14, 4, 6, base_gray());
        }

        fill_box(state, level, chunk_bb, 0, 3, 0, 0, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 15, 3, 0, 15, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 0, 15, 3, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 7, 14, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 2, 0, 0, 2, 7, base_gray());
        fill_box(state, level, chunk_bb, 15, 2, 0, 15, 2, 7, base_gray());
        fill_box(state, level, chunk_bb, 1, 2, 0, 15, 2, 0, base_gray());
        fill_box(state, level, chunk_bb, 1, 2, 7, 14, 2, 7, base_gray());
        fill_box(state, level, chunk_bb, 0, 1, 0, 0, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 15, 1, 0, 15, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 0, 15, 1, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 7, 14, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 0, 10, 1, 4, base_light());
        fill_box(state, level, chunk_bb, 6, 2, 0, 9, 2, 3, base_gray());
        fill_box(state, level, chunk_bb, 5, 3, 0, 10, 3, 4, base_light());
        place(state, level, chunk_bb, lamp_block(), 6, 2, 3);
        place(state, level, chunk_bb, lamp_block(), 9, 2, 3);
        if opening(graph, west, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
        }
        if opening(graph, west, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 7, 4, 2, 7);
        }
        if opening(graph, west, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 0, 2, 4);
        }
        if opening(graph, east, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 11, 1, 0, 12, 2, 0);
        }
        if opening(graph, east, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 11, 1, 7, 12, 2, 7);
        }
        if opening(graph, east, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 15, 1, 3, 15, 2, 4);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentDoubleXYRoom`
/// (`OceanMonumentPieces`).
struct DoubleXYRoom {
    state: PieceState,
    room: usize,
}

impl DoubleXYRoom {
    /// `OceanMonumentDoubleXYRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(2, 2, 1)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 2, 2, 1),
            room,
        }
    }
}

impl MonumentPiece for DoubleXYRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentDoubleXYRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let east = conn(graph, self.room, Direction::East);
        let west = self.room;
        let west_up = conn(graph, west, Direction::Up);
        let east_up = conn(graph, east, Direction::Up);
        if graph[self.room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                8,
                0,
                opening(graph, east, Direction::Down),
            );
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, west, Direction::Down),
            );
        }

        if graph[west_up].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 8, 1, 7, 8, 6, base_gray());
        }

        if graph[east_up].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 8, 8, 1, 14, 8, 6, base_gray());
        }

        for y in 1..=7 {
            let mut block_state = base_light();
            if y == 2 || y == 6 {
                block_state = base_gray();
            }

            fill_box(state, level, chunk_bb, 0, y, 0, 0, y, 7, block_state);
            fill_box(state, level, chunk_bb, 15, y, 0, 15, y, 7, block_state);
            fill_box(state, level, chunk_bb, 1, y, 0, 15, y, 0, block_state);
            fill_box(state, level, chunk_bb, 1, y, 7, 14, y, 7, block_state);
        }

        fill_box(state, level, chunk_bb, 2, 1, 3, 2, 7, 4, base_light());
        fill_box(state, level, chunk_bb, 3, 1, 2, 4, 7, 2, base_light());
        fill_box(state, level, chunk_bb, 3, 1, 5, 4, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 13, 1, 3, 13, 7, 4, base_light());
        fill_box(state, level, chunk_bb, 11, 1, 2, 12, 7, 2, base_light());
        fill_box(state, level, chunk_bb, 11, 1, 5, 12, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 3, 5, 3, 4, base_light());
        fill_box(state, level, chunk_bb, 10, 1, 3, 10, 3, 4, base_light());
        fill_box(state, level, chunk_bb, 5, 7, 2, 10, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 5, 5, 2, 5, 7, 2, base_light());
        fill_box(state, level, chunk_bb, 10, 5, 2, 10, 7, 2, base_light());
        fill_box(state, level, chunk_bb, 5, 5, 5, 5, 7, 5, base_light());
        fill_box(state, level, chunk_bb, 10, 5, 5, 10, 7, 5, base_light());
        place(state, level, chunk_bb, base_light(), 6, 6, 2);
        place(state, level, chunk_bb, base_light(), 9, 6, 2);
        place(state, level, chunk_bb, base_light(), 6, 6, 5);
        place(state, level, chunk_bb, base_light(), 9, 6, 5);
        fill_box(state, level, chunk_bb, 5, 4, 3, 6, 4, 4, base_light());
        fill_box(state, level, chunk_bb, 9, 4, 3, 10, 4, 4, base_light());
        place(state, level, chunk_bb, lamp_block(), 5, 4, 2);
        place(state, level, chunk_bb, lamp_block(), 5, 4, 5);
        place(state, level, chunk_bb, lamp_block(), 10, 4, 2);
        place(state, level, chunk_bb, lamp_block(), 10, 4, 5);
        if opening(graph, west, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
        }
        if opening(graph, west, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 7, 4, 2, 7);
        }
        if opening(graph, west, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 0, 2, 4);
        }
        if opening(graph, east, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 11, 1, 0, 12, 2, 0);
        }
        if opening(graph, east, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 11, 1, 7, 12, 2, 7);
        }
        if opening(graph, east, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 15, 1, 3, 15, 2, 4);
        }
        if opening(graph, west_up, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 5, 0, 4, 6, 0);
        }
        if opening(graph, west_up, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 5, 7, 4, 6, 7);
        }
        if opening(graph, west_up, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 5, 3, 0, 6, 4);
        }
        if opening(graph, east_up, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 11, 5, 0, 12, 6, 0);
        }
        if opening(graph, east_up, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 11, 5, 7, 12, 6, 7);
        }
        if opening(graph, east_up, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 15, 5, 3, 15, 6, 4);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentDoubleYRoom`
/// (`OceanMonumentPieces`).
struct DoubleYRoom {
    state: PieceState,
    room: usize,
}

impl DoubleYRoom {
    /// `OceanMonumentDoubleYRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(1, 2, 1)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 2, 1),
            room,
        }
    }
}

impl MonumentPiece for DoubleYRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentDoubleYRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if graph[self.room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, self.room, Direction::Down),
            );
        }

        let above = conn(graph, self.room, Direction::Up);
        if graph[above].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 8, 1, 6, 8, 6, base_gray());
        }

        fill_box(state, level, chunk_bb, 0, 4, 0, 0, 4, 7, base_light());
        fill_box(state, level, chunk_bb, 7, 4, 0, 7, 4, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 4, 0, 6, 4, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 4, 7, 6, 4, 7, base_light());
        fill_box(state, level, chunk_bb, 2, 4, 1, 2, 4, 2, base_light());
        fill_box(state, level, chunk_bb, 1, 4, 2, 1, 4, 2, base_light());
        fill_box(state, level, chunk_bb, 5, 4, 1, 5, 4, 2, base_light());
        fill_box(state, level, chunk_bb, 6, 4, 2, 6, 4, 2, base_light());
        fill_box(state, level, chunk_bb, 2, 4, 5, 2, 4, 6, base_light());
        fill_box(state, level, chunk_bb, 1, 4, 5, 1, 4, 5, base_light());
        fill_box(state, level, chunk_bb, 5, 4, 5, 5, 4, 6, base_light());
        fill_box(state, level, chunk_bb, 6, 4, 5, 6, 4, 5, base_light());
        let mut definition = self.room;

        // `for (int y = 1; y <= 5; y += 4)` (`OceanMonumentPieces`).
        for y in [1, 5] {
            let z = 0;
            if opening(graph, definition, Direction::South) {
                fill_box(state, level, chunk_bb, 2, y, z, 2, y + 2, z, base_light());
                fill_box(state, level, chunk_bb, 5, y, z, 5, y + 2, z, base_light());
                fill_box(state, level, chunk_bb, 3, y + 2, z, 4, y + 2, z, base_light());
            } else {
                fill_box(state, level, chunk_bb, 0, y, z, 7, y + 2, z, base_light());
                fill_box(state, level, chunk_bb, 0, y + 1, z, 7, y + 1, z, base_gray());
            }

            let north_z = 7;
            if opening(graph, definition, Direction::North) {
                fill_box(state, level, chunk_bb, 2, y, north_z, 2, y + 2, north_z, base_light());
                fill_box(state, level, chunk_bb, 5, y, north_z, 5, y + 2, north_z, base_light());
                fill_box(state, level, chunk_bb, 3, y + 2, north_z, 4, y + 2, north_z, base_light());
            } else {
                fill_box(state, level, chunk_bb, 0, y, north_z, 7, y + 2, north_z, base_light());
                fill_box(state, level, chunk_bb, 0, y + 1, north_z, 7, y + 1, north_z, base_gray());
            }

            let x = 0;
            if opening(graph, definition, Direction::West) {
                fill_box(state, level, chunk_bb, x, y, 2, x, y + 2, 2, base_light());
                fill_box(state, level, chunk_bb, x, y, 5, x, y + 2, 5, base_light());
                fill_box(state, level, chunk_bb, x, y + 2, 3, x, y + 2, 4, base_light());
            } else {
                fill_box(state, level, chunk_bb, x, y, 0, x, y + 2, 7, base_light());
                fill_box(state, level, chunk_bb, x, y + 1, 0, x, y + 1, 7, base_gray());
            }

            let east_x = 7;
            if opening(graph, definition, Direction::East) {
                fill_box(state, level, chunk_bb, east_x, y, 2, east_x, y + 2, 2, base_light());
                fill_box(state, level, chunk_bb, east_x, y, 5, east_x, y + 2, 5, base_light());
                fill_box(state, level, chunk_bb, east_x, y + 2, 3, east_x, y + 2, 4, base_light());
            } else {
                fill_box(state, level, chunk_bb, east_x, y, 0, east_x, y + 2, 7, base_light());
                fill_box(state, level, chunk_bb, east_x, y + 1, 0, east_x, y + 1, 7, base_gray());
            }

            definition = above;
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentDoubleYZRoom`
/// (`OceanMonumentPieces`).
struct DoubleYZRoom {
    state: PieceState,
    room: usize,
}

impl DoubleYZRoom {
    /// `OceanMonumentDoubleYZRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(1, 2, 2)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 2, 2),
            room,
        }
    }
}

impl MonumentPiece for DoubleYZRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentDoubleYZRoom.postProcess`
    /// (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let north = conn(graph, self.room, Direction::North);
        let south = self.room;
        let north_up = conn(graph, north, Direction::Up);
        let south_up = conn(graph, south, Direction::Up);
        if graph[self.room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                8,
                opening(graph, north, Direction::Down),
            );
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, south, Direction::Down),
            );
        }

        if graph[south_up].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 8, 1, 6, 8, 7, base_gray());
        }

        if graph[north_up].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 8, 8, 6, 8, 14, base_gray());
        }

        for y in 1..=7 {
            let mut block_state = base_light();
            if y == 2 || y == 6 {
                block_state = base_gray();
            }

            fill_box(state, level, chunk_bb, 0, y, 0, 0, y, 15, block_state);
            fill_box(state, level, chunk_bb, 7, y, 0, 7, y, 15, block_state);
            fill_box(state, level, chunk_bb, 1, y, 0, 6, y, 0, block_state);
            fill_box(state, level, chunk_bb, 1, y, 15, 6, y, 15, block_state);
        }

        for y in 1..=7 {
            let mut block_state = base_black();
            if y == 2 || y == 6 {
                block_state = lamp_block();
            }

            fill_box(state, level, chunk_bb, 3, y, 7, 4, y, 8, block_state);
        }

        if opening(graph, south, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
        }
        if opening(graph, south, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 1, 3, 7, 2, 4);
        }
        if opening(graph, south, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 0, 2, 4);
        }
        if opening(graph, north, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 15, 4, 2, 15);
        }
        if opening(graph, north, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 11, 0, 2, 12);
        }
        if opening(graph, north, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 1, 11, 7, 2, 12);
        }
        if opening(graph, south_up, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 5, 0, 4, 6, 0);
        }
        if opening(graph, south_up, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 5, 3, 7, 6, 4);
            fill_box(state, level, chunk_bb, 5, 4, 2, 6, 4, 5, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 2, 6, 3, 2, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 5, 6, 3, 5, base_light());
        }
        if opening(graph, south_up, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 5, 3, 0, 6, 4);
            fill_box(state, level, chunk_bb, 1, 4, 2, 2, 4, 5, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 2, 1, 3, 2, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 5, 1, 3, 5, base_light());
        }
        if opening(graph, north_up, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 5, 15, 4, 6, 15);
        }
        if opening(graph, north_up, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 5, 11, 0, 6, 12);
            fill_box(state, level, chunk_bb, 1, 4, 10, 2, 4, 13, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 10, 1, 3, 10, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 13, 1, 3, 13, base_light());
        }
        if opening(graph, north_up, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 5, 11, 7, 6, 12);
            fill_box(state, level, chunk_bb, 5, 4, 10, 6, 4, 13, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 10, 6, 3, 10, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 13, 6, 3, 13, base_light());
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentDoubleZRoom` (`OceanMonumentPieces`).
struct DoubleZRoom {
    state: PieceState,
    room: usize,
}

impl DoubleZRoom {
    /// `OceanMonumentDoubleZRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(1, 1, 2)` room. The fitter
    /// may hand over the south neighbour instead of the definition itself
    /// (`OceanMonumentPieces`).
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 1, 2),
            room,
        }
    }
}

impl MonumentPiece for DoubleZRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentDoubleZRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let north = conn(graph, self.room, Direction::North);
        let south = self.room;
        if graph[self.room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                8,
                opening(graph, north, Direction::Down),
            );
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, south, Direction::Down),
            );
        }

        if graph[south].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 4, 1, 6, 4, 7, base_gray());
        }

        if graph[north].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 4, 8, 6, 4, 14, base_gray());
        }

        fill_box(state, level, chunk_bb, 0, 3, 0, 0, 3, 15, base_light());
        fill_box(state, level, chunk_bb, 7, 3, 0, 7, 3, 15, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 0, 7, 3, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 15, 6, 3, 15, base_light());
        fill_box(state, level, chunk_bb, 0, 2, 0, 0, 2, 15, base_gray());
        fill_box(state, level, chunk_bb, 7, 2, 0, 7, 2, 15, base_gray());
        fill_box(state, level, chunk_bb, 1, 2, 0, 7, 2, 0, base_gray());
        fill_box(state, level, chunk_bb, 1, 2, 15, 6, 2, 15, base_gray());
        fill_box(state, level, chunk_bb, 0, 1, 0, 0, 1, 15, base_light());
        fill_box(state, level, chunk_bb, 7, 1, 0, 7, 1, 15, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 0, 7, 1, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 15, 6, 1, 15, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 1, 1, 1, 2, base_light());
        fill_box(state, level, chunk_bb, 6, 1, 1, 6, 1, 2, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 1, 1, 3, 2, base_light());
        fill_box(state, level, chunk_bb, 6, 3, 1, 6, 3, 2, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 13, 1, 1, 14, base_light());
        fill_box(state, level, chunk_bb, 6, 1, 13, 6, 1, 14, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 13, 1, 3, 14, base_light());
        fill_box(state, level, chunk_bb, 6, 3, 13, 6, 3, 14, base_light());
        fill_box(state, level, chunk_bb, 2, 1, 6, 2, 3, 6, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 6, 5, 3, 6, base_light());
        fill_box(state, level, chunk_bb, 2, 1, 9, 2, 3, 9, base_light());
        fill_box(state, level, chunk_bb, 5, 1, 9, 5, 3, 9, base_light());
        fill_box(state, level, chunk_bb, 3, 2, 6, 4, 2, 6, base_light());
        fill_box(state, level, chunk_bb, 3, 2, 9, 4, 2, 9, base_light());
        fill_box(state, level, chunk_bb, 2, 2, 7, 2, 2, 8, base_light());
        fill_box(state, level, chunk_bb, 5, 2, 7, 5, 2, 8, base_light());
        place(state, level, chunk_bb, lamp_block(), 2, 2, 5);
        place(state, level, chunk_bb, lamp_block(), 5, 2, 5);
        place(state, level, chunk_bb, lamp_block(), 2, 2, 10);
        place(state, level, chunk_bb, lamp_block(), 5, 2, 10);
        place(state, level, chunk_bb, base_light(), 2, 3, 5);
        place(state, level, chunk_bb, base_light(), 5, 3, 5);
        place(state, level, chunk_bb, base_light(), 2, 3, 10);
        place(state, level, chunk_bb, base_light(), 5, 3, 10);
        if opening(graph, south, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
        }
        if opening(graph, south, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 1, 3, 7, 2, 4);
        }
        if opening(graph, south, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 0, 2, 4);
        }
        if opening(graph, north, Direction::North) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 15, 4, 2, 15);
        }
        if opening(graph, north, Direction::West) {
            water_box(state, level, chunk_bb, sea_level, 0, 1, 11, 0, 2, 12);
        }
        if opening(graph, north, Direction::East) {
            water_box(state, level, chunk_bb, sea_level, 7, 1, 11, 7, 2, 12);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentSimpleRoom` (`OceanMonumentPieces`).
struct SimpleRoom {
    state: PieceState,
    room: usize,
    /// `mainDesign` (`OceanMonumentPieces`), drawn in the fitter
    /// (`OceanMonumentPieces`).
    main_design: i32,
}

impl SimpleRoom {
    /// `OceanMonumentSimpleRoom(Direction, RoomDefinition, RandomSource)`
    /// (`OceanMonumentPieces`): `(1, 1, 1)` rooms with a random
    /// `mainDesign` in `[0, 3)`.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize, random: &mut WorldgenRandom) -> Self {
        let main_design = random.next_int_bound(3);
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 1, 1),
            room,
            main_design,
        }
    }
}

impl MonumentPiece for SimpleRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentSimpleRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let room = self.room;
        let definition = &graph[room];
        if definition.index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, room, Direction::Down),
            );
        }

        if definition.connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 4, 1, 6, 4, 6, base_gray());
        }

        // `OceanMonumentPieces`: the short-circuit order of the
        // vanilla condition is observable — `nextBoolean` is only drawn when
        // `mainDesign != 0`.
        let center_pillar = self.main_design != 0
            && random.next_boolean()
            && !opening(graph, room, Direction::Down)
            && !opening(graph, room, Direction::Up)
            && definition.count_openings() > 1;
        if self.main_design == 0 {
            fill_box(state, level, chunk_bb, 0, 1, 0, 2, 1, 2, base_light());
            fill_box(state, level, chunk_bb, 0, 3, 0, 2, 3, 2, base_light());
            fill_box(state, level, chunk_bb, 0, 2, 0, 0, 2, 2, base_gray());
            fill_box(state, level, chunk_bb, 1, 2, 0, 2, 2, 0, base_gray());
            place(state, level, chunk_bb, lamp_block(), 1, 2, 1);
            fill_box(state, level, chunk_bb, 5, 1, 0, 7, 1, 2, base_light());
            fill_box(state, level, chunk_bb, 5, 3, 0, 7, 3, 2, base_light());
            fill_box(state, level, chunk_bb, 7, 2, 0, 7, 2, 2, base_gray());
            fill_box(state, level, chunk_bb, 5, 2, 0, 6, 2, 0, base_gray());
            place(state, level, chunk_bb, lamp_block(), 6, 2, 1);
            fill_box(state, level, chunk_bb, 0, 1, 5, 2, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 0, 3, 5, 2, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 0, 2, 5, 0, 2, 7, base_gray());
            fill_box(state, level, chunk_bb, 1, 2, 7, 2, 2, 7, base_gray());
            place(state, level, chunk_bb, lamp_block(), 1, 2, 6);
            fill_box(state, level, chunk_bb, 5, 1, 5, 7, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 5, 3, 5, 7, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 7, 2, 5, 7, 2, 7, base_gray());
            fill_box(state, level, chunk_bb, 5, 2, 7, 6, 2, 7, base_gray());
            place(state, level, chunk_bb, lamp_block(), 6, 2, 6);
            if opening(graph, room, Direction::South) {
                fill_box(state, level, chunk_bb, 3, 3, 0, 4, 3, 0, base_light());
            } else {
                fill_box(state, level, chunk_bb, 3, 3, 0, 4, 3, 1, base_light());
                fill_box(state, level, chunk_bb, 3, 2, 0, 4, 2, 0, base_gray());
                fill_box(state, level, chunk_bb, 3, 1, 0, 4, 1, 1, base_light());
            }

            if opening(graph, room, Direction::North) {
                fill_box(state, level, chunk_bb, 3, 3, 7, 4, 3, 7, base_light());
            } else {
                fill_box(state, level, chunk_bb, 3, 3, 6, 4, 3, 7, base_light());
                fill_box(state, level, chunk_bb, 3, 2, 7, 4, 2, 7, base_gray());
                fill_box(state, level, chunk_bb, 3, 1, 6, 4, 1, 7, base_light());
            }

            if opening(graph, room, Direction::West) {
                fill_box(state, level, chunk_bb, 0, 3, 3, 0, 3, 4, base_light());
            } else {
                fill_box(state, level, chunk_bb, 0, 3, 3, 1, 3, 4, base_light());
                fill_box(state, level, chunk_bb, 0, 2, 3, 0, 2, 4, base_gray());
                fill_box(state, level, chunk_bb, 0, 1, 3, 1, 1, 4, base_light());
            }

            if opening(graph, room, Direction::East) {
                fill_box(state, level, chunk_bb, 7, 3, 3, 7, 3, 4, base_light());
            } else {
                fill_box(state, level, chunk_bb, 6, 3, 3, 7, 3, 4, base_light());
                fill_box(state, level, chunk_bb, 7, 2, 3, 7, 2, 4, base_gray());
                fill_box(state, level, chunk_bb, 6, 1, 3, 7, 1, 4, base_light());
            }
        } else if self.main_design == 1 {
            fill_box(state, level, chunk_bb, 2, 1, 2, 2, 3, 2, base_light());
            fill_box(state, level, chunk_bb, 2, 1, 5, 2, 3, 5, base_light());
            fill_box(state, level, chunk_bb, 5, 1, 5, 5, 3, 5, base_light());
            fill_box(state, level, chunk_bb, 5, 1, 2, 5, 3, 2, base_light());
            place(state, level, chunk_bb, lamp_block(), 2, 2, 2);
            place(state, level, chunk_bb, lamp_block(), 2, 2, 5);
            place(state, level, chunk_bb, lamp_block(), 5, 2, 5);
            place(state, level, chunk_bb, lamp_block(), 5, 2, 2);
            fill_box(state, level, chunk_bb, 0, 1, 0, 1, 3, 0, base_light());
            fill_box(state, level, chunk_bb, 0, 1, 1, 0, 3, 1, base_light());
            fill_box(state, level, chunk_bb, 0, 1, 7, 1, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 0, 1, 6, 0, 3, 6, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 7, 7, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 7, 1, 6, 7, 3, 6, base_light());
            fill_box(state, level, chunk_bb, 6, 1, 0, 7, 3, 0, base_light());
            fill_box(state, level, chunk_bb, 7, 1, 1, 7, 3, 1, base_light());
            place(state, level, chunk_bb, base_gray(), 1, 2, 0);
            place(state, level, chunk_bb, base_gray(), 0, 2, 1);
            place(state, level, chunk_bb, base_gray(), 1, 2, 7);
            place(state, level, chunk_bb, base_gray(), 0, 2, 6);
            place(state, level, chunk_bb, base_gray(), 6, 2, 7);
            place(state, level, chunk_bb, base_gray(), 7, 2, 6);
            place(state, level, chunk_bb, base_gray(), 6, 2, 0);
            place(state, level, chunk_bb, base_gray(), 7, 2, 1);
            if !opening(graph, room, Direction::South) {
                fill_box(state, level, chunk_bb, 1, 3, 0, 6, 3, 0, base_light());
                fill_box(state, level, chunk_bb, 1, 2, 0, 6, 2, 0, base_gray());
                fill_box(state, level, chunk_bb, 1, 1, 0, 6, 1, 0, base_light());
            }

            if !opening(graph, room, Direction::North) {
                fill_box(state, level, chunk_bb, 1, 3, 7, 6, 3, 7, base_light());
                fill_box(state, level, chunk_bb, 1, 2, 7, 6, 2, 7, base_gray());
                fill_box(state, level, chunk_bb, 1, 1, 7, 6, 1, 7, base_light());
            }

            if !opening(graph, room, Direction::West) {
                fill_box(state, level, chunk_bb, 0, 3, 1, 0, 3, 6, base_light());
                fill_box(state, level, chunk_bb, 0, 2, 1, 0, 2, 6, base_gray());
                fill_box(state, level, chunk_bb, 0, 1, 1, 0, 1, 6, base_light());
            }

            if !opening(graph, room, Direction::East) {
                fill_box(state, level, chunk_bb, 7, 3, 1, 7, 3, 6, base_light());
                fill_box(state, level, chunk_bb, 7, 2, 1, 7, 2, 6, base_gray());
                fill_box(state, level, chunk_bb, 7, 1, 1, 7, 1, 6, base_light());
            }
        } else if self.main_design == 2 {
            fill_box(state, level, chunk_bb, 0, 1, 0, 0, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 7, 1, 0, 7, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 0, 6, 1, 0, base_light());
            fill_box(state, level, chunk_bb, 1, 1, 7, 6, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 0, 2, 0, 0, 2, 7, base_black());
            fill_box(state, level, chunk_bb, 7, 2, 0, 7, 2, 7, base_black());
            fill_box(state, level, chunk_bb, 1, 2, 0, 6, 2, 0, base_black());
            fill_box(state, level, chunk_bb, 1, 2, 7, 6, 2, 7, base_black());
            fill_box(state, level, chunk_bb, 0, 3, 0, 0, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 7, 3, 0, 7, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 1, 3, 0, 6, 3, 0, base_light());
            fill_box(state, level, chunk_bb, 1, 3, 7, 6, 3, 7, base_light());
            fill_box(state, level, chunk_bb, 0, 1, 3, 0, 2, 4, base_black());
            fill_box(state, level, chunk_bb, 7, 1, 3, 7, 2, 4, base_black());
            fill_box(state, level, chunk_bb, 3, 1, 0, 4, 2, 0, base_black());
            fill_box(state, level, chunk_bb, 3, 1, 7, 4, 2, 7, base_black());
            if opening(graph, room, Direction::South) {
                water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
            }
            if opening(graph, room, Direction::North) {
                water_box(state, level, chunk_bb, sea_level, 3, 1, 7, 4, 2, 7);
            }
            if opening(graph, room, Direction::West) {
                water_box(state, level, chunk_bb, sea_level, 0, 1, 3, 0, 2, 4);
            }
            if opening(graph, room, Direction::East) {
                water_box(state, level, chunk_bb, sea_level, 7, 1, 3, 7, 2, 4);
            }
        }

        if center_pillar {
            fill_box(state, level, chunk_bb, 3, 1, 3, 4, 1, 4, base_light());
            fill_box(state, level, chunk_bb, 3, 2, 3, 4, 2, 4, base_gray());
            fill_box(state, level, chunk_bb, 3, 3, 3, 4, 3, 4, base_light());
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentSimpleTopRoom`
/// (`OceanMonumentPieces`).
struct SimpleTopRoom {
    state: PieceState,
    room: usize,
}

impl SimpleTopRoom {
    /// `OceanMonumentSimpleTopRoom(Direction, RoomDefinition)`
    /// (`OceanMonumentPieces`): a `(1, 1, 1)` room.
    fn new(orientation: Direction, graph: &RoomGraph, room: usize) -> Self {
        Self {
            state: room_piece_state(orientation, graph.rooms[room].index, 1, 1, 1),
            room,
        }
    }
}

impl MonumentPiece for SimpleTopRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentSimpleTopRoom.postProcess`
    /// (`OceanMonumentPieces`).
    fn post_process(
        &self,
        graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let room = self.room;
        if graph[room].index / 25 > 0 {
            generate_default_floor(
                state,
                level,
                chunk_bb,
                0,
                0,
                opening(graph, room, Direction::Down),
            );
        }

        if graph[room].connections[dir_i(Direction::Up)].is_none() {
            generate_box_on_fill_only(state, level, chunk_bb, 1, 4, 1, 6, 4, 6, base_gray());
        }

        // `OceanMonumentPieces`: the sponge columns.
        for x in 1..=6 {
            for z in 1..=6 {
                if random.next_int_bound(3) != 0 {
                    let y0 = 2 + if random.next_int_bound(4) == 0 { 0 } else { 1 };
                    let wet_sponge = block("minecraft:wet_sponge").default_state();
                    fill_box(state, level, chunk_bb, x, y0, z, x, 3, z, wet_sponge);
                }
            }
        }

        fill_box(state, level, chunk_bb, 0, 1, 0, 0, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 7, 1, 0, 7, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 0, 6, 1, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 1, 7, 6, 1, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 2, 0, 0, 2, 7, base_black());
        fill_box(state, level, chunk_bb, 7, 2, 0, 7, 2, 7, base_black());
        fill_box(state, level, chunk_bb, 1, 2, 0, 6, 2, 0, base_black());
        fill_box(state, level, chunk_bb, 1, 2, 7, 6, 2, 7, base_black());
        fill_box(state, level, chunk_bb, 0, 3, 0, 0, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 7, 3, 0, 7, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 0, 6, 3, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 3, 7, 6, 3, 7, base_light());
        fill_box(state, level, chunk_bb, 0, 1, 3, 0, 2, 4, base_black());
        fill_box(state, level, chunk_bb, 7, 1, 3, 7, 2, 4, base_black());
        fill_box(state, level, chunk_bb, 3, 1, 0, 4, 2, 0, base_black());
        fill_box(state, level, chunk_bb, 3, 1, 7, 4, 2, 7, base_black());
        if opening(graph, room, Direction::South) {
            water_box(state, level, chunk_bb, sea_level, 3, 1, 0, 4, 2, 0);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentWingRoom` (`OceanMonumentPieces`).
struct WingRoom {
    state: PieceState,
    /// `mainDesign` (`OceanMonumentPieces`): the wing's `& 1` bit of
    /// the `nextInt()` the building drew (`OceanMonumentPieces`).
    main_design: i32,
}

impl WingRoom {
    /// `OceanMonumentWingRoom(Direction, BoundingBox, int)`
    /// (`OceanMonumentPieces`).
    fn new(orientation: Direction, bounding_box: BoundingBox, random_value: i32) -> Self {
        Self {
            state: PieceState::new(1, bounding_box).with_orientation(Some(orientation)),
            main_design: random_value & 1,
        }
    }
}

impl MonumentPiece for WingRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentWingRoom.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        _graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if self.main_design == 0 {
            for i in 0..4 {
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    10 - i,
                    3 - i,
                    20 - i,
                    12 + i,
                    3 - i,
                    20,
                    base_light(),
                );
            }

            fill_box(state, level, chunk_bb, 7, 0, 6, 15, 0, 16, base_light());
            fill_box(state, level, chunk_bb, 6, 0, 6, 6, 3, 20, base_light());
            fill_box(state, level, chunk_bb, 16, 0, 6, 16, 3, 20, base_light());
            fill_box(state, level, chunk_bb, 7, 1, 7, 7, 1, 20, base_light());
            fill_box(state, level, chunk_bb, 15, 1, 7, 15, 1, 20, base_light());
            fill_box(state, level, chunk_bb, 7, 1, 6, 9, 3, 6, base_light());
            fill_box(state, level, chunk_bb, 13, 1, 6, 15, 3, 6, base_light());
            fill_box(state, level, chunk_bb, 8, 1, 7, 9, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 13, 1, 7, 14, 1, 7, base_light());
            fill_box(state, level, chunk_bb, 9, 0, 5, 13, 0, 5, base_light());
            fill_box(state, level, chunk_bb, 10, 0, 7, 12, 0, 7, base_black());
            fill_box(state, level, chunk_bb, 8, 0, 10, 8, 0, 12, base_black());
            fill_box(state, level, chunk_bb, 14, 0, 10, 14, 0, 12, base_black());

            let mut z = 18;
            while z >= 7 {
                place(state, level, chunk_bb, lamp_block(), 6, 3, z);
                place(state, level, chunk_bb, lamp_block(), 16, 3, z);
                z -= 3;
            }

            place(state, level, chunk_bb, lamp_block(), 10, 0, 10);
            place(state, level, chunk_bb, lamp_block(), 12, 0, 10);
            place(state, level, chunk_bb, lamp_block(), 10, 0, 12);
            place(state, level, chunk_bb, lamp_block(), 12, 0, 12);
            place(state, level, chunk_bb, lamp_block(), 8, 3, 6);
            place(state, level, chunk_bb, lamp_block(), 14, 3, 6);
            place(state, level, chunk_bb, base_light(), 4, 2, 4);
            place(state, level, chunk_bb, lamp_block(), 4, 1, 4);
            place(state, level, chunk_bb, base_light(), 4, 0, 4);
            place(state, level, chunk_bb, base_light(), 18, 2, 4);
            place(state, level, chunk_bb, lamp_block(), 18, 1, 4);
            place(state, level, chunk_bb, base_light(), 18, 0, 4);
            place(state, level, chunk_bb, base_light(), 4, 2, 18);
            place(state, level, chunk_bb, lamp_block(), 4, 1, 18);
            place(state, level, chunk_bb, base_light(), 4, 0, 18);
            place(state, level, chunk_bb, base_light(), 18, 2, 18);
            place(state, level, chunk_bb, lamp_block(), 18, 1, 18);
            place(state, level, chunk_bb, base_light(), 18, 0, 18);
            place(state, level, chunk_bb, base_light(), 9, 7, 20);
            place(state, level, chunk_bb, base_light(), 13, 7, 20);
            fill_box(state, level, chunk_bb, 6, 0, 21, 7, 4, 21, base_light());
            fill_box(state, level, chunk_bb, 15, 0, 21, 16, 4, 21, base_light());
            spawn_elder(state, level, chunk_bb, 11, 2, 16);
        } else if self.main_design == 1 {
            fill_box(state, level, chunk_bb, 9, 3, 18, 13, 3, 20, base_light());
            fill_box(state, level, chunk_bb, 9, 0, 18, 9, 2, 18, base_light());
            fill_box(state, level, chunk_bb, 13, 0, 18, 13, 2, 18, base_light());
            let mut x = 9;

            for _ in 0..2 {
                place(state, level, chunk_bb, base_light(), x, 6, 20);
                place(state, level, chunk_bb, lamp_block(), x, 5, 20);
                place(state, level, chunk_bb, base_light(), x, 4, 20);
                x = 13;
            }

            fill_box(state, level, chunk_bb, 7, 3, 7, 15, 3, 14, base_light());
            let mut pillar_x = 10;

            for _ in 0..2 {
                fill_box(state, level, chunk_bb, pillar_x, 0, 10, pillar_x, 6, 10, base_light());
                fill_box(state, level, chunk_bb, pillar_x, 0, 12, pillar_x, 6, 12, base_light());
                place(state, level, chunk_bb, lamp_block(), pillar_x, 0, 10);
                place(state, level, chunk_bb, lamp_block(), pillar_x, 0, 12);
                place(state, level, chunk_bb, lamp_block(), pillar_x, 4, 10);
                place(state, level, chunk_bb, lamp_block(), pillar_x, 4, 12);
                pillar_x = 12;
            }

            let mut side_x = 8;

            for _ in 0..2 {
                fill_box(state, level, chunk_bb, side_x, 0, 7, side_x, 2, 7, base_light());
                fill_box(state, level, chunk_bb, side_x, 0, 14, side_x, 2, 14, base_light());
                side_x = 14;
            }

            fill_box(state, level, chunk_bb, 8, 3, 8, 8, 3, 13, base_black());
            fill_box(state, level, chunk_bb, 14, 3, 8, 14, 3, 13, base_black());
            spawn_elder(state, level, chunk_bb, 11, 5, 13);
        }
    }
}

/// `OceanMonumentPieces.OceanMonumentPenthouse` (`OceanMonumentPieces`).
struct Penthouse {
    state: PieceState,
}

impl Penthouse {
    /// `OceanMonumentPenthouse(Direction, BoundingBox)`
    /// (`OceanMonumentPieces`).
    fn new(orientation: Direction, bounding_box: BoundingBox) -> Self {
        Self {
            state: PieceState::new(1, bounding_box).with_orientation(Some(orientation)),
        }
    }
}

impl MonumentPiece for Penthouse {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `OceanMonumentPenthouse.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        _graph: &[RoomDefinition],
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        fill_box(state, level, chunk_bb, 2, -1, 2, 11, -1, 11, base_light());
        fill_box(state, level, chunk_bb, 0, -1, 0, 1, -1, 11, base_gray());
        fill_box(state, level, chunk_bb, 12, -1, 0, 13, -1, 11, base_gray());
        fill_box(state, level, chunk_bb, 2, -1, 0, 11, -1, 1, base_gray());
        fill_box(state, level, chunk_bb, 2, -1, 12, 11, -1, 13, base_gray());
        fill_box(state, level, chunk_bb, 0, 0, 0, 0, 0, 13, base_light());
        fill_box(state, level, chunk_bb, 13, 0, 0, 13, 0, 13, base_light());
        fill_box(state, level, chunk_bb, 1, 0, 0, 12, 0, 0, base_light());
        fill_box(state, level, chunk_bb, 1, 0, 13, 12, 0, 13, base_light());

        let mut i = 2;
        while i <= 11 {
            place(state, level, chunk_bb, lamp_block(), 0, 0, i);
            place(state, level, chunk_bb, lamp_block(), 13, 0, i);
            place(state, level, chunk_bb, lamp_block(), i, 0, 0);
            i += 3;
        }

        fill_box(state, level, chunk_bb, 2, 0, 3, 4, 0, 9, base_light());
        fill_box(state, level, chunk_bb, 9, 0, 3, 11, 0, 9, base_light());
        fill_box(state, level, chunk_bb, 4, 0, 9, 9, 0, 11, base_light());
        place(state, level, chunk_bb, base_light(), 5, 0, 8);
        place(state, level, chunk_bb, base_light(), 8, 0, 8);
        place(state, level, chunk_bb, base_light(), 10, 0, 10);
        place(state, level, chunk_bb, base_light(), 3, 0, 10);
        fill_box(state, level, chunk_bb, 3, 0, 3, 3, 0, 7, base_black());
        fill_box(state, level, chunk_bb, 10, 0, 3, 10, 0, 7, base_black());
        fill_box(state, level, chunk_bb, 6, 0, 10, 7, 0, 10, base_black());
        let mut x = 3;

        for _ in 0..2 {
            let mut z = 2;
            while z <= 8 {
                fill_box(state, level, chunk_bb, x, 0, z, x, 2, z, base_light());
                z += 3;
            }

            x = 10;
        }

        fill_box(state, level, chunk_bb, 5, 0, 10, 5, 2, 10, base_light());
        fill_box(state, level, chunk_bb, 8, 0, 10, 8, 2, 10, base_light());
        fill_box(state, level, chunk_bb, 6, -1, 7, 7, -1, 8, base_black());
        water_box(state, level, chunk_bb, sea_level, 6, -1, 3, 7, -1, 4);
        spawn_elder(state, level, chunk_bb, 6, 1, 6);
    }
}

// ---------------------------------------------------------------------------
// The building
// ---------------------------------------------------------------------------

/// `OceanMonumentPieces.MonumentBuilding` (`OceanMonumentPieces`).
pub struct MonumentBuilding {
    pub state: PieceState,
    /// The room arena the child rooms read (`RoomDefinition` references in
    /// vanilla).
    graph: RoomGraph,
    /// `childPieces` (`OceanMonumentPieces`): a plain list whose
    /// entries are only post-processed, never added to the pieces container.
    children: Vec<Box<dyn MonumentPiece>>,
}

impl MonumentBuilding {
    /// `MonumentBuilding(RandomSource, int, int, Direction)`
    /// (`OceanMonumentPieces`).
    ///
    /// The box uses the literal `23` height vanilla passes, not `HEIGHT`.
    /// RNG order: `generateRoomGraph`, one `nextInt(3)` per simple room in
    /// fitting order, then `nextInt()` for the wing rooms.
    pub fn new(random: &mut WorldgenRandom, west: i32, north: i32, direction: Direction) -> Self {
        let state = PieceState::new(
            0,
            make_bounding_box(west, 39, north, direction, 58, 23, 58),
        )
        .with_orientation(Some(direction));
        let (mut graph, order) = generate_room_graph(random);
        graph.rooms[graph.source].claimed = true;
        let mut children: Vec<Box<dyn MonumentPiece>> = Vec::new();
        children.push(Box::new(EntryRoom::new(direction, &graph, graph.source)));
        children.push(Box::new(CoreRoom::new(direction, &graph, graph.core)));

        for room in order {
            if !graph.rooms[room].claimed && !graph.rooms[room].is_special() {
                for fitter in FITTERS {
                    if fitter.fits(&graph.rooms, room) {
                        children.push(fitter.create(&mut graph, direction, room, random));
                        break;
                    }
                }
            }
        }

        let offset = piece_world_pos(&state, 9, 0, 22);
        for child in children.iter_mut() {
            child.move_bounding_box(offset.x, offset.y, offset.z);
        }

        let left_wing = BoundingBox::from_corners(
            piece_world_pos(&state, 1, 1, 1),
            piece_world_pos(&state, 23, 8, 21),
        );
        let right_wing = BoundingBox::from_corners(
            piece_world_pos(&state, 34, 1, 1),
            piece_world_pos(&state, 56, 8, 21),
        );
        let penthouse = BoundingBox::from_corners(
            piece_world_pos(&state, 22, 13, 22),
            piece_world_pos(&state, 35, 17, 35),
        );
        // `int wingRandom = random.nextInt()` then `wingRandom++` per wing
        // (`OceanMonumentPieces`): the left wing gets the
        // pre-increment value.
        let mut wing_random = random.next_int();
        children.push(Box::new(WingRoom::new(direction, left_wing, wing_random)));
        wing_random = wing_random.wrapping_add(1);
        children.push(Box::new(WingRoom::new(direction, right_wing, wing_random)));
        children.push(Box::new(Penthouse::new(direction, penthouse)));

        Self { state, graph, children }
    }

    /// `MonumentBuilding.generateWing` (`OceanMonumentPieces`)
    /// (`random` is unused there too).
    fn generate_wing(
        &self,
        is_flipped: bool,
        xoff: i32,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, xoff, 0, xoff + 23, 20) {
            fill_box(state, level, chunk_bb, xoff, 0, 0, xoff + 24, 0, 20, base_gray());
            water_box(state, level, chunk_bb, sea_level, xoff, 1, 0, xoff + 24, 10, 20);

            for i in 0..4 {
                fill_box(state, level, chunk_bb, xoff + i, i + 1, i, xoff + i, i + 1, 20, base_light());
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    xoff + i + 7,
                    i + 5,
                    i + 7,
                    xoff + i + 7,
                    i + 5,
                    20,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    xoff + 17 - i,
                    i + 5,
                    i + 7,
                    xoff + 17 - i,
                    i + 5,
                    20,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    xoff + 24 - i,
                    i + 1,
                    i,
                    xoff + 24 - i,
                    i + 1,
                    20,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    xoff + i + 1,
                    i + 1,
                    i,
                    xoff + 23 - i,
                    i + 1,
                    i,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    xoff + i + 8,
                    i + 5,
                    i + 7,
                    xoff + 16 - i,
                    i + 5,
                    i + 7,
                    base_light(),
                );
            }

            fill_box(state, level, chunk_bb, xoff + 4, 4, 4, xoff + 6, 4, 20, base_gray());
            fill_box(state, level, chunk_bb, xoff + 7, 4, 4, xoff + 17, 4, 6, base_gray());
            fill_box(state, level, chunk_bb, xoff + 18, 4, 4, xoff + 20, 4, 20, base_gray());
            fill_box(state, level, chunk_bb, xoff + 11, 8, 11, xoff + 13, 8, 20, base_gray());
            place(state, level, chunk_bb, dot_deco_data(), xoff + 12, 9, 12);
            place(state, level, chunk_bb, dot_deco_data(), xoff + 12, 9, 15);
            place(state, level, chunk_bb, dot_deco_data(), xoff + 12, 9, 18);
            let left_pos = xoff + if is_flipped { 19 } else { 5 };
            let right_pos = xoff + if is_flipped { 5 } else { 19 };

            let mut z = 20;
            while z >= 5 {
                place(state, level, chunk_bb, dot_deco_data(), left_pos, 5, z);
                z -= 3;
            }

            let mut z = 19;
            while z >= 7 {
                place(state, level, chunk_bb, dot_deco_data(), right_pos, 5, z);
                z -= 3;
            }

            for i in 0..4 {
                let pos = if is_flipped {
                    xoff + 24 - (17 - i * 3)
                } else {
                    xoff + 17 - i * 3
                };
                place(state, level, chunk_bb, dot_deco_data(), pos, 5, 5);
            }

            place(state, level, chunk_bb, dot_deco_data(), right_pos, 5, 5);
            fill_box(state, level, chunk_bb, xoff + 11, 1, 12, xoff + 13, 7, 12, base_gray());
            fill_box(state, level, chunk_bb, xoff + 12, 1, 11, xoff + 12, 7, 13, base_gray());
        }
    }

    /// `MonumentBuilding.generateEntranceArchs`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_entrance_archs(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 22, 5, 35, 17) {
            water_box(state, level, chunk_bb, sea_level, 25, 0, 0, 32, 8, 20);

            for i in 0..4 {
                let z = 5 + i * 4;
                fill_box(state, level, chunk_bb, 24, 2, z, 24, 4, z, base_light());
                fill_box(state, level, chunk_bb, 22, 4, z, 23, 4, z, base_light());
                place(state, level, chunk_bb, base_light(), 25, 5, z);
                place(state, level, chunk_bb, base_light(), 26, 6, z);
                place(state, level, chunk_bb, lamp_block(), 26, 5, z);
                fill_box(state, level, chunk_bb, 33, 2, z, 33, 4, z, base_light());
                fill_box(state, level, chunk_bb, 34, 4, z, 35, 4, z, base_light());
                place(state, level, chunk_bb, base_light(), 32, 5, z);
                place(state, level, chunk_bb, base_light(), 31, 6, z);
                place(state, level, chunk_bb, lamp_block(), 31, 5, z);
                fill_box(state, level, chunk_bb, 27, 6, z, 30, 6, z, base_gray());
            }
        }
    }

    /// `MonumentBuilding.generateEntranceWall`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_entrance_wall(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 15, 20, 42, 21) {
            fill_box(state, level, chunk_bb, 15, 0, 21, 42, 0, 21, base_gray());
            water_box(state, level, chunk_bb, sea_level, 26, 1, 21, 31, 3, 21);
            fill_box(state, level, chunk_bb, 21, 12, 21, 36, 12, 21, base_gray());
            fill_box(state, level, chunk_bb, 17, 11, 21, 40, 11, 21, base_gray());
            fill_box(state, level, chunk_bb, 16, 10, 21, 41, 10, 21, base_gray());
            fill_box(state, level, chunk_bb, 15, 7, 21, 42, 9, 21, base_gray());
            fill_box(state, level, chunk_bb, 16, 6, 21, 41, 6, 21, base_gray());
            fill_box(state, level, chunk_bb, 17, 5, 21, 40, 5, 21, base_gray());
            fill_box(state, level, chunk_bb, 21, 4, 21, 36, 4, 21, base_gray());
            fill_box(state, level, chunk_bb, 22, 3, 21, 26, 3, 21, base_gray());
            fill_box(state, level, chunk_bb, 31, 3, 21, 35, 3, 21, base_gray());
            fill_box(state, level, chunk_bb, 23, 2, 21, 25, 2, 21, base_gray());
            fill_box(state, level, chunk_bb, 32, 2, 21, 34, 2, 21, base_gray());
            fill_box(state, level, chunk_bb, 28, 4, 20, 29, 4, 21, base_light());
            place(state, level, chunk_bb, base_light(), 27, 3, 21);
            place(state, level, chunk_bb, base_light(), 30, 3, 21);
            place(state, level, chunk_bb, base_light(), 26, 2, 21);
            place(state, level, chunk_bb, base_light(), 31, 2, 21);
            place(state, level, chunk_bb, base_light(), 25, 1, 21);
            place(state, level, chunk_bb, base_light(), 32, 1, 21);

            for i in 0..7 {
                place(state, level, chunk_bb, base_black(), 28 - i, 6 + i, 21);
                place(state, level, chunk_bb, base_black(), 29 + i, 6 + i, 21);
            }

            for i in 0..4 {
                place(state, level, chunk_bb, base_black(), 28 - i, 9 + i, 21);
                place(state, level, chunk_bb, base_black(), 29 + i, 9 + i, 21);
            }

            place(state, level, chunk_bb, base_black(), 28, 12, 21);
            place(state, level, chunk_bb, base_black(), 29, 12, 21);

            for i in 0..3 {
                place(state, level, chunk_bb, base_black(), 22 - i * 2, 8, 21);
                place(state, level, chunk_bb, base_black(), 22 - i * 2, 9, 21);
                place(state, level, chunk_bb, base_black(), 35 + i * 2, 8, 21);
                place(state, level, chunk_bb, base_black(), 35 + i * 2, 9, 21);
            }

            water_box(state, level, chunk_bb, sea_level, 15, 13, 21, 42, 15, 21);
            water_box(state, level, chunk_bb, sea_level, 15, 1, 21, 15, 6, 21);
            water_box(state, level, chunk_bb, sea_level, 16, 1, 21, 16, 5, 21);
            water_box(state, level, chunk_bb, sea_level, 17, 1, 21, 20, 4, 21);
            water_box(state, level, chunk_bb, sea_level, 21, 1, 21, 21, 3, 21);
            water_box(state, level, chunk_bb, sea_level, 22, 1, 21, 22, 2, 21);
            water_box(state, level, chunk_bb, sea_level, 23, 1, 21, 24, 1, 21);
            water_box(state, level, chunk_bb, sea_level, 42, 1, 21, 42, 6, 21);
            water_box(state, level, chunk_bb, sea_level, 41, 1, 21, 41, 5, 21);
            water_box(state, level, chunk_bb, sea_level, 37, 1, 21, 40, 4, 21);
            water_box(state, level, chunk_bb, sea_level, 36, 1, 21, 36, 3, 21);
            water_box(state, level, chunk_bb, sea_level, 33, 1, 21, 34, 1, 21);
            water_box(state, level, chunk_bb, sea_level, 35, 1, 21, 35, 2, 21);
        }
    }

    /// `MonumentBuilding.generateRoofPiece`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_roof_piece(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 21, 21, 36, 36) {
            fill_box(state, level, chunk_bb, 21, 0, 22, 36, 0, 36, base_gray());
            water_box(state, level, chunk_bb, sea_level, 21, 1, 22, 36, 23, 36);

            for i in 0..4 {
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    21 + i,
                    13 + i,
                    21 + i,
                    36 - i,
                    13 + i,
                    21 + i,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    21 + i,
                    13 + i,
                    36 - i,
                    36 - i,
                    13 + i,
                    36 - i,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    21 + i,
                    13 + i,
                    22 + i,
                    21 + i,
                    13 + i,
                    35 - i,
                    base_light(),
                );
                fill_box(
                    state,
                    level,
                    chunk_bb,
                    36 - i,
                    13 + i,
                    22 + i,
                    36 - i,
                    13 + i,
                    35 - i,
                    base_light(),
                );
            }

            fill_box(state, level, chunk_bb, 25, 16, 25, 32, 16, 32, base_gray());
            fill_box(state, level, chunk_bb, 25, 17, 25, 25, 19, 25, base_light());
            fill_box(state, level, chunk_bb, 32, 17, 25, 32, 19, 25, base_light());
            fill_box(state, level, chunk_bb, 25, 17, 32, 25, 19, 32, base_light());
            fill_box(state, level, chunk_bb, 32, 17, 32, 32, 19, 32, base_light());
            place(state, level, chunk_bb, base_light(), 26, 20, 26);
            place(state, level, chunk_bb, base_light(), 27, 21, 27);
            place(state, level, chunk_bb, lamp_block(), 27, 20, 27);
            place(state, level, chunk_bb, base_light(), 26, 20, 31);
            place(state, level, chunk_bb, base_light(), 27, 21, 30);
            place(state, level, chunk_bb, lamp_block(), 27, 20, 30);
            place(state, level, chunk_bb, base_light(), 31, 20, 31);
            place(state, level, chunk_bb, base_light(), 30, 21, 30);
            place(state, level, chunk_bb, lamp_block(), 30, 20, 30);
            place(state, level, chunk_bb, base_light(), 31, 20, 26);
            place(state, level, chunk_bb, base_light(), 30, 21, 27);
            place(state, level, chunk_bb, lamp_block(), 30, 20, 27);
            fill_box(state, level, chunk_bb, 28, 21, 27, 29, 21, 27, base_gray());
            fill_box(state, level, chunk_bb, 27, 21, 28, 27, 21, 29, base_gray());
            fill_box(state, level, chunk_bb, 28, 21, 30, 29, 21, 30, base_gray());
            fill_box(state, level, chunk_bb, 30, 21, 28, 30, 21, 29, base_gray());
        }
    }

    /// `MonumentBuilding.generateLowerWall`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_lower_wall(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 0, 21, 6, 58) {
            fill_box(state, level, chunk_bb, 0, 0, 21, 6, 0, 57, base_gray());
            water_box(state, level, chunk_bb, sea_level, 0, 1, 21, 6, 7, 57);
            fill_box(state, level, chunk_bb, 4, 4, 21, 6, 4, 53, base_gray());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, i, i + 1, 21, i, i + 1, 57 - i, base_light());
            }

            let mut z = 23;
            while z < 53 {
                place(state, level, chunk_bb, dot_deco_data(), 5, 5, z);
                z += 3;
            }

            place(state, level, chunk_bb, dot_deco_data(), 5, 5, 52);

            for i in 0..4 {
                fill_box(state, level, chunk_bb, i, i + 1, 21, i, i + 1, 57 - i, base_light());
            }

            fill_box(state, level, chunk_bb, 4, 1, 52, 6, 3, 52, base_gray());
            fill_box(state, level, chunk_bb, 5, 1, 51, 5, 3, 53, base_gray());
        }

        if chunk_intersects(state, chunk_bb, 51, 21, 58, 58) {
            fill_box(state, level, chunk_bb, 51, 0, 21, 57, 0, 57, base_gray());
            water_box(state, level, chunk_bb, sea_level, 51, 1, 21, 57, 7, 57);
            fill_box(state, level, chunk_bb, 51, 4, 21, 53, 4, 53, base_gray());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, 57 - i, i + 1, 21, 57 - i, i + 1, 57 - i, base_light());
            }

            let mut z = 23;
            while z < 53 {
                place(state, level, chunk_bb, dot_deco_data(), 52, 5, z);
                z += 3;
            }

            place(state, level, chunk_bb, dot_deco_data(), 52, 5, 52);
            fill_box(state, level, chunk_bb, 51, 1, 52, 53, 3, 52, base_gray());
            fill_box(state, level, chunk_bb, 52, 1, 51, 52, 3, 53, base_gray());
        }

        if chunk_intersects(state, chunk_bb, 0, 51, 57, 57) {
            fill_box(state, level, chunk_bb, 7, 0, 51, 50, 0, 57, base_gray());
            water_box(state, level, chunk_bb, sea_level, 7, 1, 51, 50, 10, 57);

            for i in 0..4 {
                fill_box(state, level, chunk_bb, i + 1, i + 1, 57 - i, 56 - i, i + 1, 57 - i, base_light());
            }
        }
    }

    /// `MonumentBuilding.generateMiddleWall`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_middle_wall(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 7, 21, 13, 50) {
            fill_box(state, level, chunk_bb, 7, 0, 21, 13, 0, 50, base_gray());
            water_box(state, level, chunk_bb, sea_level, 7, 1, 21, 13, 10, 50);
            fill_box(state, level, chunk_bb, 11, 8, 21, 13, 8, 53, base_gray());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, i + 7, i + 5, 21, i + 7, i + 5, 54, base_light());
            }

            let mut z = 21;
            while z <= 45 {
                place(state, level, chunk_bb, dot_deco_data(), 12, 9, z);
                z += 3;
            }
        }

        if chunk_intersects(state, chunk_bb, 44, 21, 50, 54) {
            fill_box(state, level, chunk_bb, 44, 0, 21, 50, 0, 50, base_gray());
            water_box(state, level, chunk_bb, sea_level, 44, 1, 21, 50, 10, 50);
            fill_box(state, level, chunk_bb, 44, 8, 21, 46, 8, 53, base_gray());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, 50 - i, i + 5, 21, 50 - i, i + 5, 54, base_light());
            }

            let mut z = 21;
            while z <= 45 {
                place(state, level, chunk_bb, dot_deco_data(), 45, 9, z);
                z += 3;
            }
        }

        if chunk_intersects(state, chunk_bb, 8, 44, 49, 54) {
            fill_box(state, level, chunk_bb, 14, 0, 44, 43, 0, 50, base_gray());
            water_box(state, level, chunk_bb, sea_level, 14, 1, 44, 43, 10, 50);

            let mut x = 12;
            while x <= 45 {
                place(state, level, chunk_bb, dot_deco_data(), x, 9, 45);
                place(state, level, chunk_bb, dot_deco_data(), x, 9, 52);
                if x == 12 || x == 18 || x == 24 || x == 33 || x == 39 || x == 45 {
                    place(state, level, chunk_bb, dot_deco_data(), x, 9, 47);
                    place(state, level, chunk_bb, dot_deco_data(), x, 9, 50);
                    place(state, level, chunk_bb, dot_deco_data(), x, 10, 45);
                    place(state, level, chunk_bb, dot_deco_data(), x, 10, 46);
                    place(state, level, chunk_bb, dot_deco_data(), x, 10, 51);
                    place(state, level, chunk_bb, dot_deco_data(), x, 10, 52);
                    place(state, level, chunk_bb, dot_deco_data(), x, 11, 47);
                    place(state, level, chunk_bb, dot_deco_data(), x, 11, 50);
                    place(state, level, chunk_bb, dot_deco_data(), x, 12, 48);
                    place(state, level, chunk_bb, dot_deco_data(), x, 12, 49);
                }
                x += 3;
            }

            for i in 0..3 {
                fill_box(state, level, chunk_bb, 8 + i, 5 + i, 54, 49 - i, 5 + i, 54, base_gray());
            }

            fill_box(state, level, chunk_bb, 11, 8, 54, 46, 8, 54, base_light());
            fill_box(state, level, chunk_bb, 14, 8, 44, 43, 8, 53, base_gray());
        }
    }

    /// `MonumentBuilding.generateUpperWall`
    /// (`OceanMonumentPieces`) (`random` is unused there too).
    fn generate_upper_wall(
        &self,
        level: &mut dyn StructureLevel,
        sea_level: i32,
        chunk_bb: &BoundingBox,
    ) {
        let state = &self.state;
        if chunk_intersects(state, chunk_bb, 14, 21, 20, 43) {
            fill_box(state, level, chunk_bb, 14, 0, 21, 20, 0, 43, base_gray());
            water_box(state, level, chunk_bb, sea_level, 14, 1, 22, 20, 14, 43);
            fill_box(state, level, chunk_bb, 18, 12, 22, 20, 12, 39, base_gray());
            fill_box(state, level, chunk_bb, 18, 12, 21, 20, 12, 21, base_light());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, i + 14, i + 9, 21, i + 14, i + 9, 43 - i, base_light());
            }

            let mut z = 23;
            while z <= 39 {
                place(state, level, chunk_bb, dot_deco_data(), 19, 13, z);
                z += 3;
            }
        }

        if chunk_intersects(state, chunk_bb, 37, 21, 43, 43) {
            fill_box(state, level, chunk_bb, 37, 0, 21, 43, 0, 43, base_gray());
            water_box(state, level, chunk_bb, sea_level, 37, 1, 22, 43, 14, 43);
            fill_box(state, level, chunk_bb, 37, 12, 22, 39, 12, 39, base_gray());
            fill_box(state, level, chunk_bb, 37, 12, 21, 39, 12, 21, base_light());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, 43 - i, i + 9, 21, 43 - i, i + 9, 43 - i, base_light());
            }

            let mut z = 23;
            while z <= 39 {
                place(state, level, chunk_bb, dot_deco_data(), 38, 13, z);
                z += 3;
            }
        }

        if chunk_intersects(state, chunk_bb, 15, 37, 42, 43) {
            fill_box(state, level, chunk_bb, 21, 0, 37, 36, 0, 43, base_gray());
            water_box(state, level, chunk_bb, sea_level, 21, 1, 37, 36, 14, 43);
            fill_box(state, level, chunk_bb, 21, 12, 37, 36, 12, 39, base_gray());

            for i in 0..4 {
                fill_box(state, level, chunk_bb, 15 + i, i + 9, 43 - i, 42 - i, i + 9, 43 - i, base_light());
            }

            let mut x = 21;
            while x <= 36 {
                place(state, level, chunk_bb, dot_deco_data(), x, 13, 38);
                x += 3;
            }
        }
    }
}

impl StructurePiece for MonumentBuilding {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.OCEAN_MONUMENT_BUILDING` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "OMB"
    }

    /// `MonumentBuilding.postProcess` (`OceanMonumentPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        let sea_level = generator.sea_level();
        let water_height = cmp::max(sea_level, 64) - state.bounding_box.min_y;
        water_box(state, level, chunk_bb, sea_level, 0, 0, 0, 58, water_height, 58);
        self.generate_wing(false, 0, level, sea_level, chunk_bb);
        self.generate_wing(true, 33, level, sea_level, chunk_bb);
        self.generate_entrance_archs(level, sea_level, chunk_bb);
        self.generate_entrance_wall(level, sea_level, chunk_bb);
        self.generate_roof_piece(level, sea_level, chunk_bb);
        self.generate_lower_wall(level, sea_level, chunk_bb);
        self.generate_middle_wall(level, sea_level, chunk_bb);
        self.generate_upper_wall(level, sea_level, chunk_bb);

        for pillar_x in 0..7 {
            let mut pillar_z = 0;
            while pillar_z < 7 {
                if pillar_z == 0 && pillar_x == 3 {
                    pillar_z = 6;
                }

                let bx = pillar_x * 9;
                let bz = pillar_z * 9;

                for w in 0..4 {
                    for d in 0..4 {
                        place(state, level, chunk_bb, base_light(), bx + w, 0, bz + d);
                        fill_column_down(state, level, base_light(), bx + w, -1, bz + d, chunk_bb);
                    }
                }

                if pillar_x != 0 && pillar_x != 6 {
                    pillar_z += 6;
                } else {
                    pillar_z += 1;
                }
            }
        }

        for i in 0..5 {
            water_box(state, level, chunk_bb, sea_level, -1 - i, i * 2, -1 - i, -1 - i, 23, 58 + i);
            water_box(state, level, chunk_bb, sea_level, 58 + i, i * 2, -1 - i, 58 + i, 23, 58 + i);
            water_box(state, level, chunk_bb, sea_level, 0 - i, i * 2, -1 - i, 57 + i, 23, -1 - i);
            water_box(state, level, chunk_bb, sea_level, 0 - i, i * 2, 58 + i, 57 + i, 23, 58 + i);
        }

        for child in &self.children {
            if child.bounding_box().intersects(chunk_bb) {
                child.post_process(&self.graph.rooms, level, generator, random, chunk_bb);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The structure
// ---------------------------------------------------------------------------

/// `RandomSupport.SEED_UNIQUIFIER` (`RandomSupport`) — local copy: the
/// identical helper in `structure::template` is private to that module.
static SEED_UNIQUIFIER: AtomicI64 = AtomicI64::new(8682522807148012);

/// `RandomSupport.generateUniqueSeed` (`RandomSupport`):
/// `SEED_UNIQUIFIER.updateAndGet(c -> c * 1181783497276652981L) ^ nanoTime`.
fn generate_unique_seed() -> i64 {
    let updated = match SEED_UNIQUIFIER.fetch_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |current| Some(current.wrapping_mul(1181783497276652981)),
    ) {
        // `fetch_update` returns the PREVIOUS value; the updated one is it
        // times the multiplier again.
        Ok(previous) | Err(previous) => previous.wrapping_mul(1181783497276652981),
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    updated ^ nanos
}

/// `OceanMonumentStructure` (`OceanMonumentStructure`).
pub struct OceanMonumentStructure;

impl OceanMonumentStructure {
    /// `OceanMonumentStructure.CODEC` = `simpleCodec(OceanMonumentStructure::new)`
    /// (`OceanMonumentStructure`): the only config is the shared
    /// `Structure.StructureSettings`, which the registry loader parses.
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }

    /// `OceanMonumentStructure.createTopPiece`
    /// (`OceanMonumentStructure`).
    fn create_top_piece(chunk_pos: ChunkPos, random: &mut WorldgenRandom) -> MonumentBuilding {
        let west = (chunk_pos.x << 4) - BIOME_RANGE_CHECK;
        let north = (chunk_pos.z << 4) - BIOME_RANGE_CHECK;
        let orientation = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        MonumentBuilding::new(random, west, north, orientation)
    }

    /// `OceanMonumentStructure.generatePieces` (`OceanMonumentStructure`).
    fn generate_pieces(
        builder: &mut StructurePiecesBuilder,
        chunk_pos: ChunkPos,
        random: &mut WorldgenRandom,
    ) {
        builder.add_piece(Box::new(Self::create_top_piece(chunk_pos, random)));
    }

    /// `OceanMonumentStructure.regeneratePiecesAfterLoad`
    /// (`OceanMonumentStructure`): rebuild the building from the
    /// saved top piece's box and the level seed after a world reload, keeping
    /// the saved orientation when there is one.
    pub fn regenerate_pieces_after_load(
        chunk_pos: ChunkPos,
        seed: i64,
        saved_pieces: PiecesContainer,
    ) -> PiecesContainer {
        if saved_pieces.is_empty() {
            return saved_pieces;
        }

        let mut random =
            WorldgenRandom::new(RandomSource::create(generate_unique_seed()));
        random.set_large_feature_seed(seed, chunk_pos.x, chunk_pos.z);
        let old_top_piece = &saved_pieces.pieces()[0];
        let old_bounding_box = *old_top_piece.get_bounding_box();
        let west = old_bounding_box.min_x;
        let north = old_bounding_box.min_z;
        let default_orientation = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        let orientation = old_top_piece.get_orientation().unwrap_or(default_orientation);
        let top_piece = MonumentBuilding::new(&mut random, west, north, orientation);
        let mut result = StructurePiecesBuilder::new();
        result.add_piece(Box::new(top_piece));
        result.build()
    }
}

impl StructureBehavior for OceanMonumentStructure {
    /// `StructureType.OCEAN_MONUMENT` (`StructureType`).
    fn type_id(&self) -> &'static str {
        "minecraft:ocean_monument"
    }

    /// `OceanMonumentStructure.findGenerationPoint`
    /// (`OceanMonumentStructure`): every biome in the 29-block cube
    /// around the chunk's `(9, 9)` column at sea level must be in
    /// `minecraft:required_ocean_monument_surrounding`.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let offset_x = (ctx.chunk_pos.x << 4) + 9;
        let offset_z = (ctx.chunk_pos.z << 4) + 9;
        let sea_level = ctx.chunk_generator.sea_level();
        let tag = mc_data::tags::get(BIOME_TAG_REGISTRY, REQUIRED_OCEAN_MONUMENT_SURROUNDING)
            .expect("required_ocean_monument_surrounding is a vanilla biome tag");
        for biome in get_biomes_within(
            ctx.biome_source,
            &ctx.sampler,
            offset_x,
            sea_level,
            offset_z,
            BIOME_RANGE_CHECK,
        ) {
            if !tag.contains(&(biome as i32)) {
                return None;
            }
        }
        
        let chunk_pos = ctx.chunk_pos;
        on_top_of_chunk_center(ctx, HeightmapType::OceanFloorWg, rs, move |builder, _rs| {
            Self::generate_pieces(builder, chunk_pos, random);
        })
    }
}

