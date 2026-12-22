//! `StrongholdStructure`
//! (50 lines) and `StrongholdPieces` (1766 lines): the stronghold's
//! generation stub, the weighted piece table, the start staircase and the
//! thirteen corridor / crossing / room / library / portal-room pieces.
//!
//! Vanilla drives piece generation from four blocks of shared mutable state:
//! the `PieceWeight` list (`currentPieces` with its per-class `placeCount`s
//! and `totalWeight`), `imposedPiece`, and the `StartPiece`'s `previousPiece` /
//! `portalRoomPiece` / `pendingChildren` (`StrongholdPieces`,
//! ). The `StructurePiecesBuilder` is the ordered piece list every
//! `findCollisionPiece` scans, and `generateAndAddPiece`
//! (`StrongholdPieces`) appends to `pendingChildren` instead of
//! recursing: `StrongholdStructure.generatePieces`
//! (`StrongholdStructure`) then drains that queue, picking a random
//! index each round. The frozen `StructurePiece::add_children` signature
//! reaches none of it, so the port follows `mineshaft.rs`: a module-private
//! `StrongholdPiece` trait whose `gen_children` takes that state and the piece
//! list, plus a `StrongholdGen` holding the state and a `PieceList` holding
//! the ordered pieces. `pending_children` holds `PieceList` indices, which is
//! exactly the list-order the vanilla queue's `remove(pos)` walks.
//!
//! `StrongholdPieces.StartPiece.getLocatorPosition`
//! (`StrongholdPieces`) is not ported: nothing in this port
//! calls `StructurePiece::locator_position`. The `CompoundTag` constructors
//! and `addAdditionalSaveData` overrides of every piece are not ported
//! either: the port does not deserialize or serialize structure pieces.
//!
//! `StrongholdPieces.PieceWeight` objects are compared by identity
//! (`piece == startPiece.previousPiece`, `StrongholdPieces`, and
//! `imposedPiece`) and removed from `currentPieces` when exhausted
//! the port keeps the eleven `STRONGHOLD_PIECE_WEIGHTS` entries as
//! the `PieceClass` enum, so identity is the enum value and removal drops it
//! from the `current_pieces` vec.

use std::cell::Cell;

use crate::random_state::RandomState;
use crate::structure::piece::{
    BlockSelector, Direction, PieceState, StructurePiece, block, create_bounding_box, create_chest,
    generate_box, generate_box_selector, generate_maybe_box, make_bounding_box,
    maybe_generate_block, piece_place_block, piece_world_pos, set_spawner_entity_id,
};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, StructureBehavior, StructureLevel,
    StructurePiecesBuilder,
};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

/// `StrongholdPieces.SMALL_DOOR_WIDTH` (`StrongholdPieces`).
const SMALL_DOOR_WIDTH: i32 = 3;
/// `StrongholdPieces.SMALL_DOOR_HEIGHT` (`StrongholdPieces`).
const SMALL_DOOR_HEIGHT: i32 = 3;
/// `StrongholdPieces.MAX_DEPTH` (`StrongholdPieces`).
const MAX_DEPTH: i32 = 50;
/// `StrongholdPieces.LOWEST_Y_POSITION` (`StrongholdPieces`).
const LOWEST_Y_POSITION: i32 = 10;
/// `StrongholdPieces.MAGIC_START_Y` (`StrongholdPieces`): the start
/// staircase always begins at y=64.
pub const MAGIC_START_Y: i32 = 64;

/// `BuiltInLootTables.STRONGHOLD_CORRIDOR`.
const STRONGHOLD_CORRIDOR: &str = "minecraft:chests/stronghold_corridor";
/// `BuiltInLootTables.STRONGHOLD_LIBRARY`.
const STRONGHOLD_LIBRARY: &str = "minecraft:chests/stronghold_library";
/// `BuiltInLootTables.STRONGHOLD_CROSSING`.
const STRONGHOLD_CROSSING: &str = "minecraft:chests/stronghold_crossing";

/// `StructurePiece.CAVE_AIR` (`StructurePiece`).
fn cave_air() -> BlockState {
    block("minecraft:cave_air").default_state()
}

/// `RandomSource.nextBoolean()` (`BitRandomSource`) for the
/// generation `WorldgenRandom`, which does not expose the legacy
/// `nextBoolean` convenience (`WorldgenRandom extends BitRandomSource` in
/// vanilla, so the same `next(1) != 0` draw).
fn next_boolean(random: &mut WorldgenRandom) -> bool {
    random.next(1) != 0
}

// ---------------------------------------------------------------------------
// The weighted piece table
// ---------------------------------------------------------------------------

/// `StrongholdPieces.PieceWeight.pieceClass` (`StrongholdPieces`).
/// The enum order is the `STRONGHOLD_PIECE_WEIGHTS` order
/// (`StrongholdPieces`), which is the order `currentPieces` starts
/// in and the order the weighted pick walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PieceClass {
    Straight,
    PrisonHall,
    LeftTurn,
    RightTurn,
    RoomCrossing,
    StraightStairsDown,
    StairsDown,
    FiveCrossing,
    ChestCorridor,
    Library,
    PortalRoom,
}

/// `StrongholdPieces.STRONGHOLD_PIECE_WEIGHTS` (`StrongholdPieces`):
/// `(class, weight, maxPlaceCount)`. The `Library` and `PortalRoom` entries are
/// the two `PieceWeight` subclasses with an extra `doPlace` depth gate
/// (`StrongholdPieces`), which `do_place` applies.
const PIECE_WEIGHTS: [(PieceClass, i32, i32); 11] = [
    (PieceClass::Straight, 40, 0),
    (PieceClass::PrisonHall, 5, 5),
    (PieceClass::LeftTurn, 20, 0),
    (PieceClass::RightTurn, 20, 0),
    (PieceClass::RoomCrossing, 10, 6),
    (PieceClass::StraightStairsDown, 5, 5),
    (PieceClass::StairsDown, 5, 5),
    (PieceClass::FiveCrossing, 5, 4),
    (PieceClass::ChestCorridor, 5, 4),
    (PieceClass::Library, 10, 2),
    (PieceClass::PortalRoom, 20, 1),
];

/// `PieceWeight.weight` (`StrongholdPieces`).
fn weight_of(class: PieceClass) -> i32 {
    PIECE_WEIGHTS[class as usize].1
}

/// `PieceWeight.maxPlaceCount` (`StrongholdPieces`).
fn max_place_count(class: PieceClass) -> i32 {
    PIECE_WEIGHTS[class as usize].2
}

/// `PieceWeight.isValid` (`StrongholdPieces`).
fn is_valid_piece(class: PieceClass, place_count: i32) -> bool {
    let max = max_place_count(class);
    max == 0 || place_count < max
}

/// `PieceWeight.doPlace` (`StrongholdPieces`) plus the `Library`
/// and `PortalRoom` overrides (`StrongholdPieces`).
fn do_place(class: PieceClass, place_count: i32, depth: i32) -> bool {
    if !is_valid_piece(class, place_count) {
        return false;
    }
    match class {
        PieceClass::Library => depth > 4,
        PieceClass::PortalRoom => depth > 5,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// The piece list
// ---------------------------------------------------------------------------

/// Vanilla keeps every generated piece in one ordered list — the
/// `StructurePiecesBuilder` — which `findCollisionPiece` scans
/// (`StructurePiece`) and which `generatePieces` fills while
/// draining `pendingChildren`. Rust cannot hold `&mut Vec` and a `&dyn` into
/// the same vector, so a slot keeps the piece's bounding box (the only thing
/// the collision scan reads) while the piece object is lifted out for the
/// duration of its own `addChildren`.
#[derive(Default)]
struct PieceList {
    slots: Vec<Slot>,
    /// Creation order, the order vanilla's `findCollisionPiece` scans.
    boxes: Vec<BoundingBox>,
}

struct Slot {
    bb: BoundingBox,
    piece: Option<Box<dyn StrongholdPiece>>,
}

impl PieceList {
    fn new() -> Self {
        Self::default()
    }

    /// `StructurePiecesBuilder.addPiece` (`StructurePiecesBuilder`):
    /// the new piece joins the collision list immediately.
    fn add_piece(&mut self, piece: Box<dyn StrongholdPiece>) -> usize {
        let bb = *piece.get_bounding_box();
        self.slots.push(Slot {
            bb,
            piece: Some(piece),
        });
        self.boxes.push(bb);
        self.slots.len() - 1
    }

    /// `StructurePieceAccessor.findCollisionPiece` (`StructurePiece`)
    /// for the `createPiece` probes: the pieces created so far, in creation
    /// order.
    fn find_collision(&self, box_: &BoundingBox) -> Option<usize> {
        self.boxes.iter().position(|bb| bb.intersects(box_))
    }

    /// `StructurePiecesBuilder.getBoundingBox` (`StructurePiecesBuilder`).
    fn bounding_box(&self) -> BoundingBox {
        create_bounding_box(self.boxes.iter())
    }

    /// Lift the piece out of its slot: the box stays in `boxes` so the piece
    /// itself still blocks `findCollisionPiece` while it expands its own
    /// children, exactly like vanilla's still-listed piece.
    fn take(&mut self, idx: usize) -> Box<dyn StrongholdPiece> {
        self.slots[idx]
            .piece
            .take()
            .expect("stronghold piece slot is filled before expansion")
    }

    fn put_back(&mut self, idx: usize, piece: Box<dyn StrongholdPiece>) {
        self.slots[idx].piece = Some(piece);
    }

    /// `StructurePiecesBuilder.offsetPiecesVertically`
    /// (`StructurePiecesBuilder`): `piece.move(0, dy, 0)`.
    fn offset_vertically(&mut self, dy: i32) {
        for slot in self.slots.iter_mut() {
            let bb = match slot.piece.as_mut() {
                Some(piece) => {
                    piece.move_piece(0, dy, 0);
                    *piece.get_bounding_box()
                }
                None => slot.bb.moved(0, dy, 0),
            };
            slot.bb = bb;
        }
        self.boxes = self.slots.iter().map(|s| s.bb).collect();
    }

    /// `StructurePiecesBuilder.moveBelowSeaLevel`
    /// (`StructurePiecesBuilder`).
    fn move_below_sea_level(
        &mut self,
        sea_level: i32,
        min_y: i32,
        random: &mut WorldgenRandom,
        offset: i32,
    ) -> i32 {
        let max_y = sea_level - offset;
        let bb = self.bounding_box();
        let mut y1_pos = bb.y_span() + min_y + 1;
        if y1_pos < max_y {
            y1_pos += random.next_int_bound(max_y - y1_pos);
        }
        let dy = y1_pos - bb.max_y;
        self.offset_vertically(dy);
        dy
    }

    fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn into_pieces(self) -> Vec<Box<dyn StructurePiece>> {
        self.slots
            .into_iter()
            .map(|s| {
                s.piece
                    .expect("every stronghold piece slot is filled after generation")
                    .into_structure_piece()
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Generation-wide state
// ---------------------------------------------------------------------------

/// The `StrongholdPieces` statics (`StrongholdPieces`) plus the
/// `StartPiece` fields the `addChildren` path reads
/// (`StrongholdPieces`); `generatePieces` rebuilds it through
/// `resetPieces` on every attempt (`StrongholdStructure`).
struct StrongholdGen {
    /// `currentPieces` (`StrongholdPieces`): the classes still in the
    /// pick list, in `STRONGHOLD_PIECE_WEIGHTS` order.
    current_pieces: Vec<PieceClass>,
    /// `PieceWeight.placeCount` per class (`StrongholdPieces`).
    place_counts: [i32; 11],
    /// `totalWeight` (`StrongholdPieces`), summed over
    /// `current_pieces` by `update_piece_weight`.
    total_weight: i32,
    /// `imposedPiece` (`StrongholdPieces`).
    imposed_piece: Option<PieceClass>,
    /// `StartPiece.previousPiece` (`StrongholdPieces`).
    previous_piece: Option<PieceClass>,
    /// `StartPiece.portalRoomPiece == null` (`StrongholdPieces`),
    /// kept as the `PieceList` index of the portal room.
    portal_room: Option<usize>,
    /// `StartPiece.pendingChildren` (`StrongholdPieces`): the
    /// `PieceList` indices whose `addChildren` still has to run, in creation
    /// order.
    pending_children: Vec<usize>,
    /// `startPiece.getBoundingBox().minX()` (`StrongholdPieces`).
    start_min_x: i32,
    /// `startPiece.getBoundingBox().minZ()` (`StrongholdPieces`).
    start_min_z: i32,
}

impl StrongholdGen {
    /// `StrongholdPieces.resetPieces` (`StrongholdPieces`): resets
    /// every `placeCount` to 0, restores `currentPieces` to the full table
    /// order and clears `imposedPiece`.
    fn reset(start_min_x: i32, start_min_z: i32) -> Self {
        Self {
            current_pieces: PIECE_WEIGHTS.iter().map(|(class, _, _)| *class).collect(),
            place_counts: [0; 11],
            total_weight: 0,
            imposed_piece: None,
            previous_piece: None,
            portal_room: None,
            pending_children: Vec::new(),
            start_min_x,
            start_min_z,
        }
    }

    /// `StrongholdPieces.updatePieceWeight` (`StrongholdPieces`):
    /// `hasAnyPieces` only counts entries with a non-zero `maxPlaceCount` that
    /// still have room, `totalWeight` sums the weights of `currentPieces` —
    /// exhausted entries were already removed.
    fn update_piece_weight(&mut self) -> bool {
        let mut has_any_pieces = false;
        self.total_weight = 0;
        for i in 0..self.current_pieces.len() {
            let class = self.current_pieces[i];
            let place_count = self.place_counts[class as usize];
            let max = max_place_count(class);
            if max > 0 && place_count < max {
                has_any_pieces = true;
            }
            self.total_weight += weight_of(class);
        }
        has_any_pieces
    }
}

// ---------------------------------------------------------------------------
// The generation algorithm
// ---------------------------------------------------------------------------

/// `StrongholdPieces.findAndCreatePieceFactory` (`StrongholdPieces`).
#[allow(clippy::too_many_arguments)]
fn find_and_create_piece_factory(
    class: PieceClass,
    list: &PieceList,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<Box<dyn StrongholdPiece>> {
    Some(match class {
        PieceClass::Straight => Box::new(Straight::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::PrisonHall => Box::new(PrisonHall::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::LeftTurn => Box::new(LeftTurn::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::RightTurn => Box::new(RightTurn::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::RoomCrossing => Box::new(RoomCrossing::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::StraightStairsDown => Box::new(StraightStairsDown::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::StairsDown => Box::new(StairsDown::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::FiveCrossing => Box::new(FiveCrossing::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::ChestCorridor => Box::new(ChestCorridor::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::Library => Box::new(Library::create_piece(
            list, random, foot_x, foot_y, foot_z, direction, depth,
        )?),
        PieceClass::PortalRoom => Box::new(PortalRoom::create_piece(
            list, foot_x, foot_y, foot_z, direction, depth,
        )?),
    })
}

/// `StrongholdPieces.generatePieceFromSmallDoor` (`StrongholdPieces`).
fn generate_piece_from_small_door(
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<Box<dyn StrongholdPiece>> {
    if !gen_ctx.update_piece_weight() {
        return None;
    }

    if let Some(class) = gen_ctx.imposed_piece.take() {
        let piece =
            find_and_create_piece_factory(class, list, random, foot_x, foot_y, foot_z, direction, depth);
        if piece.is_some() {
            return piece;
        }
    }

    let mut num_attempts = 0;
    while num_attempts < 5 {
        num_attempts += 1;
        let mut weight_selection = random.next_int_bound(gen_ctx.total_weight);
        let mut i = 0;
        while i < gen_ctx.current_pieces.len() {
            let class = gen_ctx.current_pieces[i];
            weight_selection -= weight_of(class);
            if weight_selection < 0 {
                if !do_place(class, gen_ctx.place_counts[class as usize], depth)
                    || gen_ctx.previous_piece == Some(class)
                {
                    break;
                }
                if let Some(piece) = find_and_create_piece_factory(
                    class, list, random, foot_x, foot_y, foot_z, direction, depth,
                ) {
                    gen_ctx.place_counts[class as usize] += 1;
                    gen_ctx.previous_piece = Some(class);
                    if !is_valid_piece(class, gen_ctx.place_counts[class as usize]) {
                        gen_ctx.current_pieces.remove(i);
                    }
                    return Some(piece);
                }
            }
            i += 1;
        }
    }

    // `StrongholdPieces`: the corridor filler fallback.
    if let Some(box_) = FillerCorridor::find_piece_box(list, random, foot_x, foot_y, foot_z, direction) {
        if box_.min_y > 1 {
            return Some(Box::new(FillerCorridor::new(depth, box_, direction)));
        }
    }
    None
}

/// `StrongholdPieces.generateAndAddPiece` (`StrongholdPieces`):
/// returns the new piece's `PieceList` index (the callers read nothing off the
/// returned piece) after adding it to the list and to the pending queue.
#[allow(clippy::too_many_arguments)]
fn generate_and_add_piece(
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    if (foot_x - gen_ctx.start_min_x).abs() > 112 || (foot_z - gen_ctx.start_min_z).abs() > 112 {
        return None;
    }
    let new_piece = generate_piece_from_small_door(
        gen_ctx,
        list,
        random,
        foot_x,
        foot_y,
        foot_z,
        direction,
        depth + 1,
    )?;
    let idx = list.add_piece(new_piece);
    gen_ctx.pending_children.push(idx);
    Some(idx)
}

// ---------------------------------------------------------------------------
// StrongholdPiece: the shared door helpers
// ---------------------------------------------------------------------------

/// `StrongholdPieces.StrongholdPiece.SmallDoorType`
/// (`StrongholdPieces`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallDoorType {
    Opening,
    WoodDoor,
    Grates,
    IronDoor,
}

/// `StrongholdPieces.StrongholdPiece.randomSmallDoor`
/// (`StrongholdPieces`).
fn random_small_door(random: &mut WorldgenRandom) -> SmallDoorType {
    match random.next_int_bound(5) {
        2 => SmallDoorType::WoodDoor,
        3 => SmallDoorType::Grates,
        4 => SmallDoorType::IronDoor,
        _ => SmallDoorType::Opening,
    }
}

/// `StrongholdPieces.StrongholdPiece.isOkBox` (`StrongholdPieces`).
fn is_ok_box(box_: &BoundingBox) -> bool {
    box_.min_y > LOWEST_Y_POSITION
}

/// `StrongholdPieces.StrongholdPiece.generateSmallDoor`
/// (`StrongholdPieces`). Vanilla passes the generation
/// `RandomSource` but never reads it.
#[allow(clippy::too_many_arguments)]
fn generate_small_door(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    _random: &mut WorldgenRandom,
    chunk_bb: &BoundingBox,
    door_type: SmallDoorType,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
) {
    let stone_bricks = block("minecraft:stone_bricks").default_state();
    match door_type {
        SmallDoorType::Opening => {
            generate_box(
                state,
                level,
                chunk_bb,
                foot_x,
                foot_y,
                foot_z,
                foot_x + SMALL_DOOR_WIDTH - 1,
                foot_y + SMALL_DOOR_HEIGHT - 1,
                foot_z,
                cave_air(),
                cave_air(),
                false,
            );
        }
        SmallDoorType::WoodDoor => {
            for (x, y) in [(0, 0), (0, 1), (0, 2), (1, 2), (2, 2), (2, 1), (2, 0)] {
                piece_place_block(state, level, stone_bricks, foot_x + x, foot_y + y, foot_z, chunk_bb);
            }
            let oak_door = block("minecraft:oak_door").default_state();
            piece_place_block(state, level, oak_door, foot_x + 1, foot_y, foot_z, chunk_bb);
            piece_place_block(
                state,
                level,
                oak_door.with_property("half", "upper").unwrap(),
                foot_x + 1,
                foot_y + 1,
                foot_z,
                chunk_bb,
            );
        }
        SmallDoorType::Grates => {
            let air = cave_air();
            piece_place_block(state, level, air, foot_x + 1, foot_y, foot_z, chunk_bb);
            piece_place_block(state, level, air, foot_x + 1, foot_y + 1, foot_z, chunk_bb);
            let west_bars = block("minecraft:iron_bars")
                .default_state()
                .with_property("west", "true")
                .unwrap();
            let east_west_bars = block("minecraft:iron_bars")
                .default_state()
                .with_property("east", "true")
                .unwrap()
                .with_property("west", "true")
                .unwrap();
            let east_bars = block("minecraft:iron_bars")
                .default_state()
                .with_property("east", "true")
                .unwrap();
            piece_place_block(state, level, west_bars, foot_x, foot_y, foot_z, chunk_bb);
            piece_place_block(state, level, west_bars, foot_x, foot_y + 1, foot_z, chunk_bb);
            piece_place_block(state, level, east_west_bars, foot_x, foot_y + 2, foot_z, chunk_bb);
            piece_place_block(state, level, east_west_bars, foot_x + 1, foot_y + 2, foot_z, chunk_bb);
            piece_place_block(state, level, east_west_bars, foot_x + 2, foot_y + 2, foot_z, chunk_bb);
            piece_place_block(state, level, east_bars, foot_x + 2, foot_y + 1, foot_z, chunk_bb);
            piece_place_block(state, level, east_bars, foot_x + 2, foot_y, foot_z, chunk_bb);
        }
        SmallDoorType::IronDoor => {
            for (x, y) in [(0, 0), (0, 1), (0, 2), (1, 2), (2, 2), (2, 1), (2, 0)] {
                piece_place_block(state, level, stone_bricks, foot_x + x, foot_y + y, foot_z, chunk_bb);
            }
            let iron_door = block("minecraft:iron_door").default_state();
            piece_place_block(state, level, iron_door, foot_x + 1, foot_y, foot_z, chunk_bb);
            piece_place_block(
                state,
                level,
                iron_door.with_property("half", "upper").unwrap(),
                foot_x + 1,
                foot_y + 1,
                foot_z,
                chunk_bb,
            );
            let button = block("minecraft:stone_button").default_state();
            piece_place_block(
                state,
                level,
                button.with_property("facing", "north").unwrap(),
                foot_x + 2,
                foot_y + 1,
                foot_z + 1,
                chunk_bb,
            );
            piece_place_block(
                state,
                level,
                button.with_property("facing", "south").unwrap(),
                foot_x + 2,
                foot_y + 1,
                foot_z - 1,
                chunk_bb,
            );
        }
    }
}

/// `this.generateBox(level, chunkBB, ..., skipAir, random, SMOOTH_STONE_SELECTOR)`
/// (`StrongholdPieces`): the shared smooth-stone selector box every
/// piece's shell is built from.
#[allow(clippy::too_many_arguments)]
fn generate_smooth_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    random: &mut WorldgenRandom,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    skip_air: bool,
) {
    generate_box_selector(
        state,
        level,
        chunk_bb,
        x0,
        y0,
        z0,
        x1,
        y1,
        z1,
        skip_air,
        random,
        &mut SmoothStoneSelector::new(),
    );
}

/// `StrongholdPieces.StrongholdPiece.generateSmallDoorChildForward`
/// (`StrongholdPieces`).
fn generate_small_door_child_forward(
    state: &PieceState,
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    x_off: i32,
    y_off: i32,
) -> Option<usize> {
    let bb = state.bounding_box;
    let depth = state.gen_depth;
    match state.orientation {
        Some(Direction::North) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x + x_off,
            bb.min_y + y_off,
            bb.min_z - 1,
            Direction::North,
            depth,
        ),
        Some(Direction::South) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x + x_off,
            bb.min_y + y_off,
            bb.max_z + 1,
            Direction::South,
            depth,
        ),
        Some(Direction::West) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x - 1,
            bb.min_y + y_off,
            bb.min_z + x_off,
            Direction::West,
            depth,
        ),
        Some(Direction::East) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.max_x + 1,
            bb.min_y + y_off,
            bb.min_z + x_off,
            Direction::East,
            depth,
        ),
        _ => None,
    }
}

/// `StrongholdPieces.StrongholdPiece.generateSmallDoorChildLeft`
/// (`StrongholdPieces`).
fn generate_small_door_child_left(
    state: &PieceState,
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    y_off: i32,
    z_off: i32,
) -> Option<usize> {
    let bb = state.bounding_box;
    let depth = state.gen_depth;
    match state.orientation {
        Some(Direction::North) | Some(Direction::South) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x - 1,
            bb.min_y + y_off,
            bb.min_z + z_off,
            Direction::West,
            depth,
        ),
        Some(Direction::West) | Some(Direction::East) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x + z_off,
            bb.min_y + y_off,
            bb.min_z - 1,
            Direction::North,
            depth,
        ),
        _ => None,
    }
}

/// `StrongholdPieces.StrongholdPiece.generateSmallDoorChildRight`
/// (`StrongholdPieces`).
fn generate_small_door_child_right(
    state: &PieceState,
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    y_off: i32,
    z_off: i32,
) -> Option<usize> {
    let bb = state.bounding_box;
    let depth = state.gen_depth;
    match state.orientation {
        Some(Direction::North) | Some(Direction::South) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.max_x + 1,
            bb.min_y + y_off,
            bb.min_z + z_off,
            Direction::East,
            depth,
        ),
        Some(Direction::West) | Some(Direction::East) => generate_and_add_piece(
            gen_ctx,
            list,
            random,
            bb.min_x + z_off,
            bb.min_y + y_off,
            bb.max_z + 1,
            Direction::South,
            depth,
        ),
        _ => None,
    }
}

/// One stronghold piece that can generate children. `gen_children` is the
/// piece's vanilla `addChildren` body; see the module docs for why it takes
/// the generation state and the piece list directly, and why the pieces
/// without an `addChildren` override (`Library`, `FillerCorridor`) keep the
/// default no-op. `self_idx` is the piece's `PieceList` index, which is what
/// `PortalRoom.addChildren` (`StrongholdPieces`) records.
trait StrongholdPiece: StructurePiece {
    fn gen_children(
        &self,
        _gen_ctx: &mut StrongholdGen,
        _list: &mut PieceList,
        _random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece>;
}

// ---------------------------------------------------------------------------
// SmoothStoneSelector
// ---------------------------------------------------------------------------

/// `StrongholdPieces.SmoothStoneSelector` (`StrongholdPieces`):
/// edge blocks pick cracked / mossy / infested stone bricks, interior blocks
/// become cave air.
struct SmoothStoneSelector {
    /// `this.next` (`StructurePiece.BlockSelector`).
    next: BlockState,
}

impl SmoothStoneSelector {
    fn new() -> Self {
        Self {
            next: BlockState::AIR,
        }
    }
}

impl BlockSelector for SmoothStoneSelector {
    /// `next` (`StrongholdPieces`).
    fn next(
        &mut self,
        random: &mut WorldgenRandom,
        _world_x: i32,
        _world_y: i32,
        _world_z: i32,
        is_edge: bool,
    ) {
        if is_edge {
            let selection = random.next_float();
            self.next = if selection < 0.2 {
                block("minecraft:cracked_stone_bricks").default_state()
            } else if selection < 0.5 {
                block("minecraft:mossy_stone_bricks").default_state()
            } else if selection < 0.55 {
                block("minecraft:infested_stone_bricks").default_state()
            } else {
                block("minecraft:stone_bricks").default_state()
            };
        } else {
            self.next = cave_air();
        }
    }

    fn get_next(&self) -> BlockState {
        self.next
    }
}

// ---------------------------------------------------------------------------
// ChestCorridor
// ---------------------------------------------------------------------------

/// `StrongholdPieces.ChestCorridor` (`StrongholdPieces`).
pub struct ChestCorridor {
    state: PieceState,
    /// `entryDoor` (`StrongholdPieces`).
    entry_door: SmallDoorType,
    /// `hasPlacedChest` (`StrongholdPieces`).
    has_placed_chest: Cell<bool>,
}

impl ChestCorridor {
    /// `ChestCorridor(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
            has_placed_chest: Cell::new(false),
        }
    }

    /// `ChestCorridor.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, 7, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for ChestCorridor {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_CHEST_CORRIDOR` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHCC"
    }

    /// `ChestCorridor.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            4,
            4,
            6,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(
            &self.state,
            level,
            random,
            chunk_bb,
            self.entry_door,
            1,
            1,
            0,
        );
        generate_small_door(
            &self.state,
            level,
            random,
            chunk_bb,
            SmallDoorType::Opening,
            1,
            1,
            6,
        );
        let stone_bricks = block("minecraft:stone_bricks").default_state();
        generate_box(
            &self.state,
            level,
            chunk_bb,
            3,
            1,
            2,
            3,
            1,
            4,
            stone_bricks,
            stone_bricks,
            false,
        );
        let slab = block("minecraft:stone_brick_slab").default_state();
        piece_place_block(&self.state, level, slab, 3, 1, 1, chunk_bb);
        piece_place_block(&self.state, level, slab, 3, 1, 5, chunk_bb);
        piece_place_block(&self.state, level, slab, 3, 2, 2, chunk_bb);
        piece_place_block(&self.state, level, slab, 3, 2, 4, chunk_bb);
        for z in 2..=4 {
            piece_place_block(&self.state, level, slab, 2, 1, z, chunk_bb);
        }
        if !self.has_placed_chest.get() && chunk_bb.is_inside_pos(piece_world_pos(&self.state, 3, 2, 3)) {
            self.has_placed_chest.set(true);
            create_chest(&self.state, level, chunk_bb, random, 3, 2, 3, STRONGHOLD_CORRIDOR);
        }
    }
}

impl StrongholdPiece for ChestCorridor {
    /// `ChestCorridor.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 1, 1);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// FillerCorridor
// ---------------------------------------------------------------------------

/// `StrongholdPieces.FillerCorridor` (`StrongholdPieces`).
pub struct FillerCorridor {
    state: PieceState,
    /// `steps` (`StrongholdPieces`).
    steps: i32,
}

impl FillerCorridor {
    /// `FillerCorridor(int, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let steps = if direction != Direction::North && direction != Direction::South {
            bounding_box.x_span()
        } else {
            bounding_box.z_span()
        };
        Self { state, steps }
    }

    /// `FillerCorridor.findPieceBox` (`StrongholdPieces`). Vanilla
    /// passes the generation `RandomSource` but never reads it.
    fn find_piece_box(
        list: &PieceList,
        _random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
    ) -> Option<BoundingBox> {
        let mut box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, 4, direction);
        let collision_piece = list.find_collision(&box_)?;
        let collision_box = list.boxes[collision_piece];
        if collision_box.min_y == box_.min_y {
            for depth in (1..=2).rev() {
                box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, depth, direction);
                if !collision_box.intersects(&box_) {
                    return Some(BoundingBox::orient_box(
                        foot_x,
                        foot_y,
                        foot_z,
                        -1,
                        -1,
                        0,
                        5,
                        5,
                        depth + 1,
                        direction,
                    ));
                }
            }
        }
        None
    }
}

impl StructurePiece for FillerCorridor {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_FILLER_CORRIDOR` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHFC"
    }

    /// `FillerCorridor.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let stone_bricks = block("minecraft:stone_bricks").default_state();
        let air = cave_air();
        for i in 0..self.steps {
            for x in 0..=4 {
                piece_place_block(&self.state, level, stone_bricks, x, 0, i, chunk_bb);
            }
            for y in 1..=3 {
                piece_place_block(&self.state, level, stone_bricks, 0, y, i, chunk_bb);
                piece_place_block(&self.state, level, air, 1, y, i, chunk_bb);
                piece_place_block(&self.state, level, air, 2, y, i, chunk_bb);
                piece_place_block(&self.state, level, air, 3, y, i, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 4, y, i, chunk_bb);
            }
            for x in 0..=4 {
                piece_place_block(&self.state, level, stone_bricks, x, 4, i, chunk_bb);
            }
        }
    }
}

impl StrongholdPiece for FillerCorridor {
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// FiveCrossing
// ---------------------------------------------------------------------------

/// `StrongholdPieces.FiveCrossing` (`StrongholdPieces`).
pub struct FiveCrossing {
    state: PieceState,
    entry_door: SmallDoorType,
    /// `leftLow` (`StrongholdPieces`).
    left_low: bool,
    /// `leftHigh` (`StrongholdPieces`).
    left_high: bool,
    /// `rightLow` (`StrongholdPieces`).
    right_low: bool,
    /// `rightHigh` (`StrongholdPieces`).
    right_high: bool,
}

impl FiveCrossing {
    /// `FiveCrossing(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let entry_door = random_small_door(random);
        let left_low = next_boolean(random);
        let left_high = next_boolean(random);
        let right_low = next_boolean(random);
        let right_high = random.next_int_bound(3) > 0;
        Self {
            state,
            entry_door,
            left_low,
            left_high,
            right_low,
            right_high,
        }
    }

    /// `FiveCrossing.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -4, -3, 0, 10, 9, 11, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for FiveCrossing {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_FIVE_CROSSING` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SH5C"
    }

    /// `FiveCrossing.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let air = cave_air();
        let slab = block("minecraft:smooth_stone_slab").default_state();
        let double_slab = slab.with_property("type", "double").unwrap();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            9,
            8,
            10,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 4, 3, 0);
        if self.left_low {
            generate_box(&self.state, level, chunk_bb, 0, 3, 1, 0, 5, 3, air, air, false);
        }
        if self.right_low {
            generate_box(&self.state, level, chunk_bb, 9, 3, 1, 9, 5, 3, air, air, false);
        }
        if self.left_high {
            generate_box(&self.state, level, chunk_bb, 0, 5, 7, 0, 7, 9, air, air, false);
        }
        if self.right_high {
            generate_box(&self.state, level, chunk_bb, 9, 5, 7, 9, 7, 9, air, air, false);
        }
        generate_box(&self.state, level, chunk_bb, 5, 1, 10, 7, 3, 10, air, air, false);
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            1,
            2,
            1,
            8,
            2,
            6,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            4,
            1,
            5,
            4,
            4,
            9,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            8,
            1,
            5,
            8,
            4,
            9,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            1,
            4,
            7,
            3,
            4,
            9,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            1,
            3,
            5,
            3,
            3,
            6,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box(&self.state, level, chunk_bb, 1, 3, 4, 3, 3, 4, slab, slab, false);
        generate_box(&self.state, level, chunk_bb, 1, 4, 6, 3, 4, 6, slab, slab, false);
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            5,
            1,
            7,
            7,
            1,
            8,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box(&self.state, level, chunk_bb, 5, 1, 9, 7, 1, 9, slab, slab, false);
        generate_box(&self.state, level, chunk_bb, 5, 2, 7, 7, 2, 7, slab, slab, false);
        generate_box(&self.state, level, chunk_bb, 4, 5, 7, 4, 5, 9, slab, slab, false);
        generate_box(&self.state, level, chunk_bb, 8, 5, 7, 8, 5, 9, slab, slab, false);
        generate_box(
            &self.state,
            level,
            chunk_bb,
            5,
            5,
            7,
            7,
            5,
            9,
            double_slab,
            double_slab,
            false,
        );
        piece_place_block(
            &self.state,
            level,
            block("minecraft:wall_torch")
                .default_state()
                .with_property("facing", "south")
                .unwrap(),
            6,
            5,
            6,
            chunk_bb,
        );
    }
}

impl StrongholdPiece for FiveCrossing {
    /// `FiveCrossing.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        let mut z_off_a = 3;
        let mut z_off_b = 5;
        let orientation = self.state.orientation;
        if orientation == Some(Direction::West) || orientation == Some(Direction::North) {
            z_off_a = 8 - z_off_a;
            z_off_b = 8 - z_off_b;
        }
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 5, 1);
        if self.left_low {
            generate_small_door_child_left(&self.state, gen_ctx, list, random, z_off_a, 1);
        }
        if self.left_high {
            generate_small_door_child_left(&self.state, gen_ctx, list, random, z_off_b, 7);
        }
        if self.right_low {
            generate_small_door_child_right(&self.state, gen_ctx, list, random, z_off_a, 1);
        }
        if self.right_high {
            generate_small_door_child_right(&self.state, gen_ctx, list, random, z_off_b, 7);
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// LeftTurn / RightTurn
// ---------------------------------------------------------------------------

/// `StrongholdPieces.LeftTurn` (`StrongholdPieces`).
pub struct LeftTurn {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl LeftTurn {
    /// `LeftTurn(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
        }
    }

    /// `LeftTurn.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, 5, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for LeftTurn {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_LEFT_TURN` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHLT"
    }

    /// `LeftTurn.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            4,
            4,
            4,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 1, 1, 0);
        let air = cave_air();
        let orientation = self.state.orientation;
        if orientation != Some(Direction::North) && orientation != Some(Direction::East) {
            generate_box(&self.state, level, chunk_bb, 4, 1, 1, 4, 3, 3, air, air, false);
        } else {
            generate_box(&self.state, level, chunk_bb, 0, 1, 1, 0, 3, 3, air, air, false);
        }
    }
}

impl StrongholdPiece for LeftTurn {
    /// `LeftTurn.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        let orientation = self.state.orientation;
        if orientation != Some(Direction::North) && orientation != Some(Direction::East) {
            generate_small_door_child_right(&self.state, gen_ctx, list, random, 1, 1);
        } else {
            generate_small_door_child_left(&self.state, gen_ctx, list, random, 1, 1);
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

/// `StrongholdPieces.RightTurn` (`StrongholdPieces`).
pub struct RightTurn {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl RightTurn {
    /// `RightTurn(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
        }
    }

    /// `RightTurn.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, 5, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for RightTurn {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_RIGHT_TURN` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHRT"
    }

    /// `RightTurn.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            4,
            4,
            4,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 1, 1, 0);
        let air = cave_air();
        let orientation = self.state.orientation;
        if orientation != Some(Direction::North) && orientation != Some(Direction::East) {
            generate_box(&self.state, level, chunk_bb, 0, 1, 1, 0, 3, 3, air, air, false);
        } else {
            generate_box(&self.state, level, chunk_bb, 4, 1, 1, 4, 3, 3, air, air, false);
        }
    }
}

impl StrongholdPiece for RightTurn {
    /// `RightTurn.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        let orientation = self.state.orientation;
        if orientation != Some(Direction::North) && orientation != Some(Direction::East) {
            generate_small_door_child_left(&self.state, gen_ctx, list, random, 1, 1);
        } else {
            generate_small_door_child_right(&self.state, gen_ctx, list, random, 1, 1);
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

/// `StrongholdPieces.Library` (`StrongholdPieces`).
pub struct Library {
    state: PieceState,
    entry_door: SmallDoorType,
    /// `isTall` (`StrongholdPieces`).
    is_tall: bool,
}

impl Library {
    /// `Library(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let entry_door = random_small_door(random);
        Self {
            state,
            entry_door,
            is_tall: bounding_box.y_span() > 6,
        }
    }

    /// `Library.createPiece` (`StrongholdPieces`): the tall 11-high
    /// box first, then the 6-high box.
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let mut box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -4, -1, 0, 14, 11, 15, direction);
        if !is_ok_box(&box_) || list.find_collision(&box_).is_some() {
            box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -4, -1, 0, 14, 6, 15, direction);
            if !is_ok_box(&box_) || list.find_collision(&box_).is_some() {
                return None;
            }
        }
        Some(Self::new(gen_depth, random, box_, direction))
    }
}

impl StructurePiece for Library {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_LIBRARY` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHLi"
    }

    /// `Library.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let current_height = if self.is_tall { 11 } else { 6 };
        let planks = block("minecraft:oak_planks").default_state();
        let bookshelf = block("minecraft:bookshelf").default_state();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            13,
            current_height - 1,
            14,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 4, 1, 0);
        // `StrongholdPieces`: `generateMaybeBox(level, chunkBB,
        // random, 0.07F, ...)`.
        generate_maybe_box(
            &self.state,
            level,
            chunk_bb,
            random,
            0.07,
            2,
            1,
            1,
            11,
            4,
            13,
            block("minecraft:cobweb").default_state(),
            block("minecraft:cobweb").default_state(),
            false,
            false,
        );
        for d in 1..=13 {
            if (d - 1) % 4 == 0 {
                generate_box(&self.state, level, chunk_bb, 1, 1, d, 1, 4, d, planks, planks, false);
                generate_box(&self.state, level, chunk_bb, 12, 1, d, 12, 4, d, planks, planks, false);
                piece_place_block(
                    &self.state,
                    level,
                    block("minecraft:wall_torch")
                        .default_state()
                        .with_property("facing", "east")
                        .unwrap(),
                    2,
                    3,
                    d,
                    chunk_bb,
                );
                piece_place_block(
                    &self.state,
                    level,
                    block("minecraft:wall_torch")
                        .default_state()
                        .with_property("facing", "west")
                        .unwrap(),
                    11,
                    3,
                    d,
                    chunk_bb,
                );
                if self.is_tall {
                    generate_box(&self.state, level, chunk_bb, 1, 6, d, 1, 9, d, planks, planks, false);
                    generate_box(&self.state, level, chunk_bb, 12, 6, d, 12, 9, d, planks, planks, false);
                }
            } else {
                generate_box(&self.state, level, chunk_bb, 1, 1, d, 1, 4, d, bookshelf, bookshelf, false);
                generate_box(&self.state, level, chunk_bb, 12, 1, d, 12, 4, d, bookshelf, bookshelf, false);
                if self.is_tall {
                    generate_box(&self.state, level, chunk_bb, 1, 6, d, 1, 9, d, bookshelf, bookshelf, false);
                    generate_box(&self.state, level, chunk_bb, 12, 6, d, 12, 9, d, bookshelf, bookshelf, false);
                }
            }
        }
        let mut d = 3;
        while d < 12 {
            generate_box(&self.state, level, chunk_bb, 3, 1, d, 4, 3, d, bookshelf, bookshelf, false);
            generate_box(&self.state, level, chunk_bb, 6, 1, d, 7, 3, d, bookshelf, bookshelf, false);
            generate_box(&self.state, level, chunk_bb, 9, 1, d, 10, 3, d, bookshelf, bookshelf, false);
            d += 2;
        }
        if self.is_tall {
            generate_box(&self.state, level, chunk_bb, 1, 5, 1, 3, 5, 13, planks, planks, false);
            generate_box(&self.state, level, chunk_bb, 10, 5, 1, 12, 5, 13, planks, planks, false);
            generate_box(&self.state, level, chunk_bb, 4, 5, 1, 9, 5, 2, planks, planks, false);
            generate_box(&self.state, level, chunk_bb, 4, 5, 12, 9, 5, 13, planks, planks, false);
            piece_place_block(&self.state, level, planks, 9, 5, 11, chunk_bb);
            piece_place_block(&self.state, level, planks, 8, 5, 11, chunk_bb);
            piece_place_block(&self.state, level, planks, 9, 5, 10, chunk_bb);
            let fence = block("minecraft:oak_fence").default_state();
            let we_fence = fence
                .with_property("west", "true")
                .unwrap()
                .with_property("east", "true")
                .unwrap();
            let ns_fence = fence
                .with_property("north", "true")
                .unwrap()
                .with_property("south", "true")
                .unwrap();
            generate_box(&self.state, level, chunk_bb, 3, 6, 3, 3, 6, 11, ns_fence, ns_fence, false);
            generate_box(&self.state, level, chunk_bb, 10, 6, 3, 10, 6, 9, ns_fence, ns_fence, false);
            generate_box(&self.state, level, chunk_bb, 4, 6, 2, 9, 6, 2, we_fence, we_fence, false);
            generate_box(&self.state, level, chunk_bb, 4, 6, 12, 7, 6, 12, we_fence, we_fence, false);
            let north_east = fence.with_property("north", "true").unwrap().with_property("east", "true").unwrap();
            let south_east = fence.with_property("south", "true").unwrap().with_property("east", "true").unwrap();
            let north_west = fence.with_property("north", "true").unwrap().with_property("west", "true").unwrap();
            piece_place_block(&self.state, level, north_east, 3, 6, 2, chunk_bb);
            piece_place_block(&self.state, level, south_east, 3, 6, 12, chunk_bb);
            piece_place_block(&self.state, level, north_west, 10, 6, 2, chunk_bb);
            for i in 0..=2 {
                piece_place_block(
                    &self.state,
                    level,
                    fence.with_property("south", "true").unwrap().with_property("west", "true").unwrap(),
                    8 + i,
                    6,
                    12 - i,
                    chunk_bb,
                );
                if i != 2 {
                    piece_place_block(
                        &self.state,
                        level,
                        fence.with_property("north", "true").unwrap().with_property("east", "true").unwrap(),
                        8 + i,
                        6,
                        11 - i,
                        chunk_bb,
                    );
                }
            }
            let ladder = block("minecraft:ladder")
                .default_state()
                .with_property("facing", "south")
                .unwrap();
            for y in 1..=7 {
                piece_place_block(&self.state, level, ladder, 10, y, 13, chunk_bb);
            }
            let east_fence = fence.with_property("east", "true").unwrap();
            piece_place_block(&self.state, level, east_fence, 6, 9, 7, chunk_bb);
            let west_fence = fence.with_property("west", "true").unwrap();
            piece_place_block(&self.state, level, west_fence, 7, 9, 7, chunk_bb);
            piece_place_block(&self.state, level, east_fence, 6, 8, 7, chunk_bb);
            piece_place_block(&self.state, level, west_fence, 7, 8, 7, chunk_bb);
            let nswe_fence = ns_fence.with_property("west", "true").unwrap().with_property("east", "true").unwrap();
            piece_place_block(&self.state, level, nswe_fence, 6, 7, 7, chunk_bb);
            piece_place_block(&self.state, level, nswe_fence, 7, 7, 7, chunk_bb);
            piece_place_block(&self.state, level, east_fence, 5, 7, 7, chunk_bb);
            piece_place_block(&self.state, level, west_fence, 8, 7, 7, chunk_bb);
            piece_place_block(&self.state, level, east_fence.with_property("north", "true").unwrap(), 6, 7, 6, chunk_bb);
            piece_place_block(&self.state, level, east_fence.with_property("south", "true").unwrap(), 6, 7, 8, chunk_bb);
            piece_place_block(&self.state, level, west_fence.with_property("north", "true").unwrap(), 7, 7, 6, chunk_bb);
            piece_place_block(&self.state, level, west_fence.with_property("south", "true").unwrap(), 7, 7, 8, chunk_bb);
            let torch = block("minecraft:torch").default_state();
            piece_place_block(&self.state, level, torch, 5, 8, 7, chunk_bb);
            piece_place_block(&self.state, level, torch, 8, 8, 7, chunk_bb);
            piece_place_block(&self.state, level, torch, 6, 8, 6, chunk_bb);
            piece_place_block(&self.state, level, torch, 6, 8, 8, chunk_bb);
            piece_place_block(&self.state, level, torch, 7, 8, 6, chunk_bb);
            piece_place_block(&self.state, level, torch, 7, 8, 8, chunk_bb);
        }
        create_chest(&self.state, level, chunk_bb, random, 3, 3, 5, STRONGHOLD_LIBRARY);
        if self.is_tall {
            piece_place_block(&self.state, level, cave_air(), 12, 9, 1, chunk_bb);
            create_chest(&self.state, level, chunk_bb, random, 12, 8, 1, STRONGHOLD_LIBRARY);
        }
    }
}

impl StrongholdPiece for Library {
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// PortalRoom
// ---------------------------------------------------------------------------

/// `StrongholdPieces.PortalRoom` (`StrongholdPieces`).
pub struct PortalRoom {
    state: PieceState,
    /// `hasPlacedSpawner` (`StrongholdPieces`).
    has_placed_spawner: Cell<bool>,
}

impl PortalRoom {
    /// `PortalRoom(int, BoundingBox, Direction)` (`StrongholdPieces`).
    pub fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            has_placed_spawner: Cell::new(false),
        }
    }

    /// `PortalRoom.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -4, -1, 0, 11, 8, 16, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for PortalRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_PORTAL_ROOM` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHPR"
    }

    /// `PortalRoom.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let lava = block("minecraft:lava").default_state();
        generate_smooth_box(&self.state, level, random, chunk_bb, 0, 0, 0, 10, 7, 15, false);
        generate_small_door(
            &self.state,
            level,
            random,
            chunk_bb,
            SmallDoorType::Grates,
            4,
            1,
            0,
        );
        generate_smooth_box(&self.state, level, random, chunk_bb, 1, 6, 1, 1, 6, 14, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 9, 6, 1, 9, 6, 14, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 2, 6, 1, 8, 6, 2, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 2, 6, 14, 8, 6, 14, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 1, 1, 1, 2, 1, 4, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 8, 1, 1, 9, 1, 4, false);
        generate_box(&self.state, level, chunk_bb, 1, 1, 1, 1, 1, 3, lava, lava, false);
        generate_box(&self.state, level, chunk_bb, 9, 1, 1, 9, 1, 3, lava, lava, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 3, 1, 8, 7, 1, 12, false);
        generate_box(&self.state, level, chunk_bb, 4, 1, 9, 6, 1, 11, lava, lava, false);
        let bars = block("minecraft:iron_bars").default_state();
        let ns_bars = bars
            .with_property("north", "true")
            .unwrap()
            .with_property("south", "true")
            .unwrap();
        let we_bars = bars
            .with_property("west", "true")
            .unwrap()
            .with_property("east", "true")
            .unwrap();
        let mut z = 3;
        while z < 14 {
            generate_box(&self.state, level, chunk_bb, 0, 3, z, 0, 4, z, ns_bars, ns_bars, false);
            generate_box(&self.state, level, chunk_bb, 10, 3, z, 10, 4, z, ns_bars, ns_bars, false);
            z += 2;
        }
        let mut x = 2;
        while x < 9 {
            generate_box(&self.state, level, chunk_bb, x, 3, 15, x, 4, 15, we_bars, we_bars, false);
            x += 2;
        }
        let stairs = block("minecraft:stone_brick_stairs")
            .default_state()
            .with_property("facing", "north")
            .unwrap();
        generate_smooth_box(&self.state, level, random, chunk_bb, 4, 1, 5, 6, 1, 7, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 4, 2, 6, 6, 2, 7, false);
        generate_smooth_box(&self.state, level, random, chunk_bb, 4, 3, 7, 6, 3, 7, false);
        for x in 4..=6 {
            piece_place_block(&self.state, level, stairs, x, 1, 4, chunk_bb);
            piece_place_block(&self.state, level, stairs, x, 2, 5, chunk_bb);
            piece_place_block(&self.state, level, stairs, x, 3, 6, chunk_bb);
        }
        let frame = block("minecraft:end_portal_frame").default_state();
        let north_frame = frame.with_property("facing", "north").unwrap();
        let south_frame = frame.with_property("facing", "south").unwrap();
        let east_frame = frame.with_property("facing", "east").unwrap();
        let west_frame = frame.with_property("facing", "west").unwrap();
        let mut all_eyes = true;
        let mut eyes = [false; 12];
        for eye in eyes.iter_mut() {
            *eye = random.next_float() > 0.9;
            all_eyes &= *eye;
        }
        let eyed = |frame: BlockState, has_eye: bool| {
            frame
                .with_property("eye", if has_eye { "true" } else { "false" })
                .unwrap()
        };
        piece_place_block(&self.state, level, eyed(north_frame, eyes[0]), 4, 3, 8, chunk_bb);
        piece_place_block(&self.state, level, eyed(north_frame, eyes[1]), 5, 3, 8, chunk_bb);
        piece_place_block(&self.state, level, eyed(north_frame, eyes[2]), 6, 3, 8, chunk_bb);
        piece_place_block(&self.state, level, eyed(south_frame, eyes[3]), 4, 3, 12, chunk_bb);
        piece_place_block(&self.state, level, eyed(south_frame, eyes[4]), 5, 3, 12, chunk_bb);
        piece_place_block(&self.state, level, eyed(south_frame, eyes[5]), 6, 3, 12, chunk_bb);
        piece_place_block(&self.state, level, eyed(east_frame, eyes[6]), 3, 3, 9, chunk_bb);
        piece_place_block(&self.state, level, eyed(east_frame, eyes[7]), 3, 3, 10, chunk_bb);
        piece_place_block(&self.state, level, eyed(east_frame, eyes[8]), 3, 3, 11, chunk_bb);
        piece_place_block(&self.state, level, eyed(west_frame, eyes[9]), 7, 3, 9, chunk_bb);
        piece_place_block(&self.state, level, eyed(west_frame, eyes[10]), 7, 3, 10, chunk_bb);
        piece_place_block(&self.state, level, eyed(west_frame, eyes[11]), 7, 3, 11, chunk_bb);
        if all_eyes {
            let portal = block("minecraft:end_portal").default_state();
            for (x, z) in [
                (4, 9),
                (5, 9),
                (6, 9),
                (4, 10),
                (5, 10),
                (6, 10),
                (4, 11),
                (5, 11),
                (6, 11),
            ] {
                piece_place_block(&self.state, level, portal, x, 3, z, chunk_bb);
            }
        }
        if !self.has_placed_spawner.get() {
            let pos = piece_world_pos(&self.state, 5, 3, 6);
            if chunk_bb.is_inside_pos(pos) {
                self.has_placed_spawner.set(true);
                level.set_block_state(pos, block("minecraft:spawner").default_state());
                // `BaseSpawner.setEntityId(EntityType.SILVERFISH, random)`
                // (`StrongholdPieces`): the vanilla `random`
                // argument only feeds the weighted-list draw of a freshly
                // placed spawner, whose list is empty.
                set_spawner_entity_id(level, pos, "minecraft:silverfish");
            }
        }
    }
}

impl StrongholdPiece for PortalRoom {
    /// `PortalRoom.addChildren` (`StrongholdPieces`): records the
    /// portal room on the start piece.
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        _list: &mut PieceList,
        _random: &mut WorldgenRandom,
        self_idx: usize,
    ) {
        gen_ctx.portal_room = Some(self_idx);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// PrisonHall
// ---------------------------------------------------------------------------

/// `StrongholdPieces.PrisonHall` (`StrongholdPieces`).
pub struct PrisonHall {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl PrisonHall {
    /// `PrisonHall(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
        }
    }

    /// `PrisonHall.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 9, 5, 11, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for PrisonHall {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_PRISON_HALL` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHPH"
    }

    /// `PrisonHall.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let air = cave_air();
        let bars = block("minecraft:iron_bars").default_state();
        let ns_bars = bars
            .with_property("north", "true")
            .unwrap()
            .with_property("south", "true")
            .unwrap();
        let nse_bars = bars
            .with_property("north", "true")
            .unwrap()
            .with_property("south", "true")
            .unwrap()
            .with_property("east", "true")
            .unwrap();
        let we_bars = bars
            .with_property("west", "true")
            .unwrap()
            .with_property("east", "true")
            .unwrap();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            8,
            4,
            10,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 1, 1, 0);
        generate_box(&self.state, level, chunk_bb, 1, 1, 10, 3, 3, 10, air, air, false);
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            4,
            1,
            1,
            4,
            3,
            1,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            4,
            1,
            3,
            4,
            3,
            3,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            4,
            1,
            7,
            4,
            3,
            7,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            4,
            1,
            9,
            4,
            3,
            9,
            false,
            random,
            &mut SmoothStoneSelector::new(),
        );
        for y in 1..=3 {
            piece_place_block(&self.state, level, ns_bars, 4, y, 4, chunk_bb);
            piece_place_block(&self.state, level, nse_bars, 4, y, 5, chunk_bb);
            piece_place_block(&self.state, level, ns_bars, 4, y, 6, chunk_bb);
            piece_place_block(&self.state, level, we_bars, 5, y, 5, chunk_bb);
            piece_place_block(&self.state, level, we_bars, 6, y, 5, chunk_bb);
            piece_place_block(&self.state, level, we_bars, 7, y, 5, chunk_bb);
        }
        piece_place_block(&self.state, level, ns_bars, 4, 3, 2, chunk_bb);
        piece_place_block(&self.state, level, ns_bars, 4, 3, 8, chunk_bb);
        let door = block("minecraft:iron_door").default_state();
        let door_bottom = door.with_property("facing", "west").unwrap();
        let door_top = door_bottom.with_property("half", "upper").unwrap();
        piece_place_block(&self.state, level, door_bottom, 4, 1, 2, chunk_bb);
        piece_place_block(&self.state, level, door_top, 4, 2, 2, chunk_bb);
        piece_place_block(&self.state, level, door_bottom, 4, 1, 8, chunk_bb);
        piece_place_block(&self.state, level, door_top, 4, 2, 8, chunk_bb);
    }
}

impl StrongholdPiece for PrisonHall {
    /// `PrisonHall.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 1, 1);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// RoomCrossing
// ---------------------------------------------------------------------------

/// `StrongholdPieces.RoomCrossing` (`StrongholdPieces`).
pub struct RoomCrossing {
    state: PieceState,
    entry_door: SmallDoorType,
    /// `type` (`StrongholdPieces`).
    ty: i32,
}

impl RoomCrossing {
    /// `RoomCrossing(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let entry_door = random_small_door(random);
        let ty = random.next_int_bound(5);
        Self {
            state,
            entry_door,
            ty,
        }
    }

    /// `RoomCrossing.createPiece` (`StrongholdPieces` family).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -4, -1, 0, 11, 7, 11, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for RoomCrossing {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_ROOM_CROSSING` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHRC"
    }

    /// `RoomCrossing.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let air = cave_air();
        let stone_bricks = block("minecraft:stone_bricks").default_state();
        let cobblestone = block("minecraft:cobblestone").default_state();
        let planks = block("minecraft:oak_planks").default_state();
        let slab = block("minecraft:smooth_stone_slab").default_state();
        let torch = block("minecraft:wall_torch").default_state();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            10,
            6,
            10,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 4, 1, 0);
        generate_box(&self.state, level, chunk_bb, 4, 1, 10, 6, 3, 10, air, air, false);
        generate_box(&self.state, level, chunk_bb, 0, 1, 4, 0, 3, 6, air, air, false);
        generate_box(&self.state, level, chunk_bb, 10, 1, 4, 10, 3, 6, air, air, false);
        match self.ty {
            0 => {
                piece_place_block(&self.state, level, stone_bricks, 5, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 5, 2, 5, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 5, 3, 5, chunk_bb);
                piece_place_block(
                    &self.state,
                    level,
                    torch.with_property("facing", "west").unwrap(),
                    4,
                    3,
                    5,
                    chunk_bb,
                );
                piece_place_block(
                    &self.state,
                    level,
                    torch.with_property("facing", "east").unwrap(),
                    6,
                    3,
                    5,
                    chunk_bb,
                );
                piece_place_block(
                    &self.state,
                    level,
                    torch.with_property("facing", "south").unwrap(),
                    5,
                    3,
                    4,
                    chunk_bb,
                );
                piece_place_block(
                    &self.state,
                    level,
                    torch.with_property("facing", "north").unwrap(),
                    5,
                    3,
                    6,
                    chunk_bb,
                );
                piece_place_block(&self.state, level, slab, 4, 1, 4, chunk_bb);
                piece_place_block(&self.state, level, slab, 4, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, slab, 4, 1, 6, chunk_bb);
                piece_place_block(&self.state, level, slab, 6, 1, 4, chunk_bb);
                piece_place_block(&self.state, level, slab, 6, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, slab, 6, 1, 6, chunk_bb);
                piece_place_block(&self.state, level, slab, 5, 1, 4, chunk_bb);
                piece_place_block(&self.state, level, slab, 5, 1, 6, chunk_bb);
            }
            1 => {
                for i in 0..5 {
                    piece_place_block(&self.state, level, stone_bricks, 3, 1, 3 + i, chunk_bb);
                    piece_place_block(&self.state, level, stone_bricks, 7, 1, 3 + i, chunk_bb);
                    piece_place_block(&self.state, level, stone_bricks, 3 + i, 1, 3, chunk_bb);
                    piece_place_block(&self.state, level, stone_bricks, 3 + i, 1, 7, chunk_bb);
                }
                piece_place_block(&self.state, level, stone_bricks, 5, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 5, 2, 5, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 5, 3, 5, chunk_bb);
                piece_place_block(
                    &self.state,
                    level,
                    block("minecraft:water").default_state(),
                    5,
                    4,
                    5,
                    chunk_bb,
                );
            }
            2 => {
                for z in 1..=9 {
                    piece_place_block(&self.state, level, cobblestone, 1, 3, z, chunk_bb);
                    piece_place_block(&self.state, level, cobblestone, 9, 3, z, chunk_bb);
                }
                for x in 1..=9 {
                    piece_place_block(&self.state, level, cobblestone, x, 3, 1, chunk_bb);
                    piece_place_block(&self.state, level, cobblestone, x, 3, 9, chunk_bb);
                }
                piece_place_block(&self.state, level, cobblestone, 5, 1, 4, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 5, 1, 6, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 5, 3, 4, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 5, 3, 6, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 4, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 6, 1, 5, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 4, 3, 5, chunk_bb);
                piece_place_block(&self.state, level, cobblestone, 6, 3, 5, chunk_bb);
                for y in 1..=3 {
                    piece_place_block(&self.state, level, cobblestone, 4, y, 4, chunk_bb);
                    piece_place_block(&self.state, level, cobblestone, 6, y, 4, chunk_bb);
                    piece_place_block(&self.state, level, cobblestone, 4, y, 6, chunk_bb);
                    piece_place_block(&self.state, level, cobblestone, 6, y, 6, chunk_bb);
                }
                piece_place_block(&self.state, level, torch, 5, 3, 5, chunk_bb);
                for z in 2..=8 {
                    piece_place_block(&self.state, level, planks, 2, 3, z, chunk_bb);
                    piece_place_block(&self.state, level, planks, 3, 3, z, chunk_bb);
                    if z <= 3 || z >= 7 {
                        piece_place_block(&self.state, level, planks, 4, 3, z, chunk_bb);
                        piece_place_block(&self.state, level, planks, 5, 3, z, chunk_bb);
                        piece_place_block(&self.state, level, planks, 6, 3, z, chunk_bb);
                    }
                    piece_place_block(&self.state, level, planks, 7, 3, z, chunk_bb);
                    piece_place_block(&self.state, level, planks, 8, 3, z, chunk_bb);
                }
                let ladder = block("minecraft:ladder")
                    .default_state()
                    .with_property("facing", "west")
                    .unwrap();
                piece_place_block(&self.state, level, ladder, 9, 1, 3, chunk_bb);
                piece_place_block(&self.state, level, ladder, 9, 2, 3, chunk_bb);
                piece_place_block(&self.state, level, ladder, 9, 3, 3, chunk_bb);
                create_chest(&self.state, level, chunk_bb, random, 3, 4, 8, STRONGHOLD_CROSSING);
            }
            _ => {}
        }
    }
}

impl StrongholdPiece for RoomCrossing {
    /// `RoomCrossing.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 4, 1);
        generate_small_door_child_left(&self.state, gen_ctx, list, random, 1, 4);
        generate_small_door_child_right(&self.state, gen_ctx, list, random, 1, 4);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// StairsDown / StartPiece
// ---------------------------------------------------------------------------

/// `StairsDown.postProcess` (`StrongholdPieces`), shared with
/// `StartPiece` (which extends `StairsDown` in vanilla).
fn stairs_down_post_process(
    state: &PieceState,
    entry_door: SmallDoorType,
    level: &mut dyn StructureLevel,
    random: &mut WorldgenRandom,
    chunk_bb: &BoundingBox,
) {
    let stone_bricks = block("minecraft:stone_bricks").default_state();
    let slab = block("minecraft:smooth_stone_slab").default_state();
    generate_box_selector(
        state,
        level,
        chunk_bb,
        0,
        0,
        0,
        4,
        10,
        4,
        true,
        random,
        &mut SmoothStoneSelector::new(),
    );
    generate_small_door(state, level, random, chunk_bb, entry_door, 1, 7, 0);
    generate_small_door(state, level, random, chunk_bb, SmallDoorType::Opening, 1, 1, 4);
    piece_place_block(state, level, stone_bricks, 2, 6, 1, chunk_bb);
    piece_place_block(state, level, stone_bricks, 1, 5, 1, chunk_bb);
    piece_place_block(state, level, slab, 1, 6, 1, chunk_bb);
    piece_place_block(state, level, stone_bricks, 1, 5, 2, chunk_bb);
    piece_place_block(state, level, stone_bricks, 1, 4, 3, chunk_bb);
    piece_place_block(state, level, slab, 1, 5, 3, chunk_bb);
    piece_place_block(state, level, stone_bricks, 2, 4, 3, chunk_bb);
    piece_place_block(state, level, stone_bricks, 3, 3, 3, chunk_bb);
    piece_place_block(state, level, slab, 3, 4, 3, chunk_bb);
    piece_place_block(state, level, stone_bricks, 3, 3, 2, chunk_bb);
    piece_place_block(state, level, stone_bricks, 3, 2, 1, chunk_bb);
    piece_place_block(state, level, slab, 3, 3, 1, chunk_bb);
    piece_place_block(state, level, stone_bricks, 2, 2, 1, chunk_bb);
    piece_place_block(state, level, stone_bricks, 1, 1, 1, chunk_bb);
    piece_place_block(state, level, slab, 1, 2, 1, chunk_bb);
    piece_place_block(state, level, stone_bricks, 1, 1, 2, chunk_bb);
    piece_place_block(state, level, slab, 1, 1, 3, chunk_bb);
}

/// `StairsDown.addChildren` (`StrongholdPieces`), shared with
/// `StartPiece`: the source staircase imposes a `FiveCrossing` on the next
/// pick.
fn stairs_down_children(
    state: &PieceState,
    is_source: bool,
    gen_ctx: &mut StrongholdGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
) {
    if is_source {
        gen_ctx.imposed_piece = Some(PieceClass::FiveCrossing);
    }
    generate_small_door_child_forward(state, gen_ctx, list, random, 1, 1);
}

/// `StrongholdPieces.StairsDown` (`StrongholdPieces`).
pub struct StairsDown {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl StairsDown {
    /// `StairsDown(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`). The `isSource` branch
    /// (`StrongholdPieces`) is only taken by `StartPiece`,
    /// which the port models as its own struct.
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
        }
    }

    /// `StairsDown.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -7, 0, 5, 11, 5, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for StairsDown {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_STAIRS_DOWN` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHSD"
    }

    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        stairs_down_post_process(&self.state, self.entry_door, level, random, chunk_bb);
    }
}

impl StrongholdPiece for StairsDown {
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        stairs_down_children(&self.state, false, gen_ctx, list, random);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

/// `StrongholdPieces.StartPiece` (`StrongholdPieces`): a `StairsDown`
/// whose `isSource` is true and whose depth is 0.
pub struct StartPiece {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl StartPiece {
    /// `StartPiece(RandomSource, int west, int north)`
    /// (`StrongholdPieces`) → `StairsDown(type, 0, west, north,
    /// getRandomHorizontalDirection(random))` (`StrongholdPieces`).
    pub fn new(random: &mut WorldgenRandom, west: i32, north: i32) -> Self {
        // `StructurePiece.getRandomHorizontalDirection`
        // (`StructurePiece`).
        let direction = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        let mut state = PieceState::new(
            0,
            make_bounding_box(west, MAGIC_START_Y, north, direction, 5, 11, 5),
        );
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: SmallDoorType::Opening,
        }
    }
}

impl StructurePiece for StartPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_START` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHStart"
    }

    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        stairs_down_post_process(&self.state, self.entry_door, level, random, chunk_bb);
    }
}

impl StrongholdPiece for StartPiece {
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        stairs_down_children(&self.state, true, gen_ctx, list, random);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// Straight
// ---------------------------------------------------------------------------

/// `StrongholdPieces.Straight` (`StrongholdPieces`).
pub struct Straight {
    state: PieceState,
    entry_door: SmallDoorType,
    /// `leftChild` (`StrongholdPieces`).
    left_child: bool,
    /// `rightChild` (`StrongholdPieces`).
    right_child: bool,
}

impl Straight {
    /// `Straight(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let entry_door = random_small_door(random);
        let left_child = random.next_int_bound(2) == 0;
        let right_child = random.next_int_bound(2) == 0;
        Self {
            state,
            entry_door,
            left_child,
            right_child,
        }
    }

    /// `Straight.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -1, 0, 5, 5, 7, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for Straight {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_STRAIGHT` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHS"
    }

    /// `Straight.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let air = cave_air();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            4,
            4,
            6,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 1, 1, 0);
        generate_small_door(
            &self.state,
            level,
            random,
            chunk_bb,
            SmallDoorType::Opening,
            1,
            1,
            6,
        );
        let torch = block("minecraft:wall_torch").default_state();
        let east_torch = torch.with_property("facing", "east").unwrap();
        let west_torch = torch.with_property("facing", "west").unwrap();
        maybe_generate_block(&self.state, level, chunk_bb, random, 0.1, 1, 2, 1, east_torch);
        maybe_generate_block(&self.state, level, chunk_bb, random, 0.1, 3, 2, 1, west_torch);
        maybe_generate_block(&self.state, level, chunk_bb, random, 0.1, 1, 2, 5, east_torch);
        maybe_generate_block(&self.state, level, chunk_bb, random, 0.1, 3, 2, 5, west_torch);
        if self.left_child {
            generate_box(&self.state, level, chunk_bb, 0, 1, 2, 0, 3, 4, air, air, false);
        }
        if self.right_child {
            generate_box(&self.state, level, chunk_bb, 4, 1, 2, 4, 3, 4, air, air, false);
        }
    }
}

impl StrongholdPiece for Straight {
    /// `Straight.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 1, 1);
        if self.left_child {
            generate_small_door_child_left(&self.state, gen_ctx, list, random, 1, 2);
        }
        if self.right_child {
            generate_small_door_child_right(&self.state, gen_ctx, list, random, 1, 2);
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// StraightStairsDown
// ---------------------------------------------------------------------------

/// `StrongholdPieces.StraightStairsDown` (`StrongholdPieces`).
pub struct StraightStairsDown {
    state: PieceState,
    entry_door: SmallDoorType,
}

impl StraightStairsDown {
    /// `StraightStairsDown(int, RandomSource, BoundingBox, Direction)`
    /// (`StrongholdPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self {
            state,
            entry_door: random_small_door(random),
        }
    }

    /// `StraightStairsDown.createPiece` (`StrongholdPieces`).
    fn create_piece(
        list: &PieceList,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        gen_depth: i32,
    ) -> Option<Self> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -7, 0, 5, 11, 8, direction);
        if is_ok_box(&box_) && list.find_collision(&box_).is_none() {
            Some(Self::new(gen_depth, random, box_, direction))
        } else {
            None
        }
    }
}

impl StructurePiece for StraightStairsDown {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.STRONGHOLD_STRAIGHT_STAIRS_DOWN`
    /// (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "SHSSD"
    }

    /// `StraightStairsDown.postProcess` (`StrongholdPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let stone_bricks = block("minecraft:stone_bricks").default_state();
        generate_box_selector(
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            4,
            10,
            7,
            true,
            random,
            &mut SmoothStoneSelector::new(),
        );
        generate_small_door(&self.state, level, random, chunk_bb, self.entry_door, 1, 7, 0);
        generate_small_door(
            &self.state,
            level,
            random,
            chunk_bb,
            SmallDoorType::Opening,
            1,
            1,
            7,
        );
        let stairs = block("minecraft:cobblestone_stairs")
            .default_state()
            .with_property("facing", "south")
            .unwrap();
        for i in 0..6 {
            piece_place_block(&self.state, level, stairs, 1, 6 - i, 1 + i, chunk_bb);
            piece_place_block(&self.state, level, stairs, 2, 6 - i, 1 + i, chunk_bb);
            piece_place_block(&self.state, level, stairs, 3, 6 - i, 1 + i, chunk_bb);
            if i < 5 {
                piece_place_block(&self.state, level, stone_bricks, 1, 5 - i, 1 + i, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 2, 5 - i, 1 + i, chunk_bb);
                piece_place_block(&self.state, level, stone_bricks, 3, 5 - i, 1 + i, chunk_bb);
            }
        }
    }
}

impl StrongholdPiece for StraightStairsDown {
    /// `StraightStairsDown.addChildren` (`StrongholdPieces`).
    fn gen_children(
        &self,
        gen_ctx: &mut StrongholdGen,
        list: &mut PieceList,
        random: &mut WorldgenRandom,
        _self_idx: usize,
    ) {
        generate_small_door_child_forward(&self.state, gen_ctx, list, random, 1, 1);
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// StrongholdStructure
// ---------------------------------------------------------------------------

/// `StrongholdStructure` (`StrongholdStructure`).
pub struct StrongholdStructure;

impl StrongholdStructure {
    /// `StrongholdStructure.CODEC` (`StrongholdStructure`):
    /// `simpleCodec(StrongholdStructure::new)` has no extra fields.
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }

    /// `StrongholdStructure.generatePieces` (`StrongholdStructure`):
    /// the `do/while` retry loop, one freshly seeded attempt per `tries`.
    fn generate_pieces(
        builder: &mut StructurePiecesBuilder,
        ctx: &GenerationContext,
        random: &mut WorldgenRandom,
    ) {
        let mut tries: i32 = 0;
        loop {
            // `builder.clear()` is the fresh `PieceList` below.
            random.set_large_feature_seed(
                ctx.seed.wrapping_add(tries as i64),
                ctx.chunk_pos.x,
                ctx.chunk_pos.z,
            );
            tries += 1;
            let west = (ctx.chunk_pos.x << 4) + 2;
            let north = (ctx.chunk_pos.z << 4) + 2;
            let mut gen_ctx = StrongholdGen::reset(west, north);
            let mut list = PieceList::new();
            let start_room = StartPiece::new(random, west, north);
            let start_idx = list.add_piece(Box::new(start_room));
            {
                let piece = list.take(start_idx);
                piece.gen_children(&mut gen_ctx, &mut list, random, start_idx);
                list.put_back(start_idx, piece);
            }
            while !gen_ctx.pending_children.is_empty() {
                let pos =
                    random.next_int_bound(gen_ctx.pending_children.len() as i32) as usize;
                let child_idx = gen_ctx.pending_children.remove(pos);
                let piece = list.take(child_idx);
                piece.gen_children(&mut gen_ctx, &mut list, random, child_idx);
                list.put_back(child_idx, piece);
            }
            list.move_below_sea_level(
                ctx.chunk_generator.sea_level(),
                ctx.chunk_generator.min_y(),
                random,
                10,
            );
            if !list.is_empty() && gen_ctx.portal_room.is_some() {
                builder.pieces = list.into_pieces();
                break;
            }
        }
    }
}

impl StructureBehavior for StrongholdStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:stronghold"
    }

    /// `StrongholdStructure.findGenerationPoint`
    /// (`StrongholdStructure`): the stub sits at
    /// `chunkPos.getWorldPosition()` — `(minBlockX, 0, minBlockZ)`
    /// (`ChunkPos`) — which is the position `isValidBiome`
    /// samples.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        _rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        Some(GenerationStub::deferred(
            BlockPos::new(ctx.chunk_pos.x << 4, 0, ctx.chunk_pos.z << 4),
            move |builder| Self::generate_pieces(builder, ctx, random),
        ))
    }
}
