//! `NetherFortressStructure`
//! (58 lines) and `NetherFortressPieces` (1630 lines): the nether fortress
//! — the start piece, the straight/crossing bridges and end fillers, the
//! castle pieces, the monster-throne blaze spawner, the nether-bridge chest
//! loot and the piece-weight table that drives the random walk.
//!
//! Vanilla's `NetherBridgePiece.addChildren` calls back into the private
//! `generateAndAddPiece`, which needs the generation-wide accessor (the
//! collision scan over every piece created so far) and the start piece's
//! mutable piece-weight state — neither is reachable from the frozen
//! `StructurePiece::add_children` signature. Like `mineshaft.rs`, this port
//! therefore keeps a module-private `FortressPiece` trait whose
//! `gen_children` takes a `FortressGen`, and leaves the public trait's
//! `add_children` at its vanilla no-op. `PieceWeight.placeCount` is reset on
//! the (static) weight arrays in `StartPiece`'s constructor, so the weights
//! live on `FortressGen` instead of in statics.
//!
//! `NetherFortressStructure.FORTRESS_ENEMIES` (the structure's mob spawn list,
//! `NetherFortressStructure`) is the [`fortress_enemies`] table
//! `NaturalSpawner.mobsAt` returns inside the fortress.

use std::cell::Cell;
use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, SingleThreadedRandomSource, WorldgenRandom};
use serde_json::Value;

use crate::mob_spawns::SpawnerData;
use crate::random_state::RandomState;
use crate::structure::piece::{
    block, create_chest, fill_column_down, generate_air_box, generate_box, make_bounding_box,
    piece_place_block, set_spawner_entity_id, Direction, PieceState, StructurePiece,
};
use crate::structure::{
    BoundingBox, ChunkGeneratorAccess, GenerationContext, GenerationStub, StructureBehavior,
    StructureLevel,
};

/// `NetherFortressPieces.MAX_DEPTH` (`NetherFortressPieces`).
const MAX_DEPTH: i32 = 30;
/// `NetherFortressPieces.MAGIC_START_Y` (`NetherFortressPieces`).
const MAGIC_START_Y: i32 = 64;
/// `NetherBridgePiece.generateAndAddPiece`'s horizontal limit
/// (`NetherFortressPieces`): 112 blocks from the start piece corner.
const MAX_DISTANCE: i32 = 112;
/// `BuiltInLootTables.NETHER_BRIDGE`.
const NETHER_BRIDGE: &str = "minecraft:chests/nether_bridge";

// ---------------------------------------------------------------------------
// Block state helpers (`Blocks.*.defaultBlockState().setValue(...)` chains)
// ---------------------------------------------------------------------------

fn nether_bricks() -> BlockState {
    block("minecraft:nether_bricks").default_state()
}

fn nether_brick_stairs() -> BlockState {
    block("minecraft:nether_brick_stairs").default_state()
}

/// `Blocks.NETHER_BRICK_STAIRS.defaultBlockState().setValue(StairBlock.FACING, dir)`.
fn stairs_facing(facing: Direction) -> BlockState {
    nether_brick_stairs()
        .with_property("facing", facing.name())
        .unwrap_or_else(|| panic!("nether_brick_stairs has no facing property"))
}

/// `Blocks.NETHER_BRICK_FENCE.defaultBlockState().setValue(...)`: the fence's
/// four connection booleans, set in the property order vanilla's chains use.
fn nb_fence(props: &[(&str, &str)]) -> BlockState {
    let mut state = block("minecraft:nether_brick_fence").default_state();
    for (key, value) in props {
        state = state
            .with_property(key, value)
            .unwrap_or_else(|| panic!("nether_brick_fence has no property {key}"));
    }
    state
}

/// `Blocks.NETHER_BRICK_FENCE.defaultBlockState()` (no connections).
fn plain_fence() -> BlockState {
    block("minecraft:nether_brick_fence").default_state()
}

/// `NETHER_BRICK_FENCE` with `NORTH`+`SOUTH`.
fn ns_fence() -> BlockState {
    nb_fence(&[("north", "true"), ("south", "true")])
}

/// `NETHER_BRICK_FENCE` with `WEST`+`EAST`.
fn we_fence() -> BlockState {
    nb_fence(&[("west", "true"), ("east", "true")])
}

/// `nsFence.setValue(EAST, true)` (`NetherFortressPieces`).
fn nse_fence() -> BlockState {
    nb_fence(&[("north", "true"), ("south", "true"), ("east", "true")])
}

/// `nsFence.setValue(WEST, true)` (`NetherFortressPieces`).
fn nsw_fence() -> BlockState {
    nb_fence(&[("north", "true"), ("south", "true"), ("west", "true")])
}

fn ne_fence() -> BlockState {
    nb_fence(&[("north", "true"), ("east", "true")])
}

fn nw_fence() -> BlockState {
    nb_fence(&[("north", "true"), ("west", "true")])
}

fn se_fence() -> BlockState {
    nb_fence(&[("south", "true"), ("east", "true")])
}

fn sw_fence() -> BlockState {
    nb_fence(&[("south", "true"), ("west", "true")])
}

fn east_fence() -> BlockState {
    nb_fence(&[("east", "true")])
}

fn west_fence() -> BlockState {
    nb_fence(&[("west", "true")])
}

// ---------------------------------------------------------------------------
// Terse wrappers for the shared piece helpers (every fortress call site is a
// `this.generateBox(...)`/`this.placeBlock(...)` with `NETHER_BRICKS`)
// ---------------------------------------------------------------------------

/// `this.generateBox(level, chunkBB, ..., edge, fill, false)`.
#[allow(clippy::too_many_arguments)]
fn gen_box(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    edge: BlockState,
    fill: BlockState,
) {
    generate_box(state, level, chunk_bb, x0, y0, z0, x1, y1, z1, edge, fill, false);
}

/// `this.generateBox(..., NETHER_BRICKS, NETHER_BRICKS, false)`.
#[allow(clippy::too_many_arguments)]
fn bricks(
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
    gen_box(state, level, chunk_bb, x0, y0, z0, x1, y1, z1, nether_bricks(), nether_bricks());
}

/// `this.generateAirBox(level, chunkBB, ...)`.
#[allow(clippy::too_many_arguments)]
fn air_box(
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
    generate_air_box(state, level, chunk_bb, x0, y0, z0, x1, y1, z1);
}

/// `this.fillColumnDown(level, NETHER_BRICKS, x, -1, z, chunkBB)`.
fn column_down(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    x: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) {
    fill_column_down(state, level, nether_bricks(), x, -1, z, chunk_bb);
}

/// `this.placeBlock(level, state, x, y, z, chunkBB)`.
fn place(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    block_state: BlockState,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) {
    piece_place_block(state, level, block_state, x, y, z, chunk_bb);
}

/// `StructurePiece.getRandomHorizontalDirection` (`StructurePiece`)
/// = `Direction.Plane.HORIZONTAL.getRandomDirection(random)`
/// (`Direction`), for a `WorldgenRandom` (`feature::Rng` has no
/// impl for it).
fn random_horizontal_direction(random: &mut WorldgenRandom) -> Direction {
    Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize]
}

// ---------------------------------------------------------------------------
// The piece-weight table (`NetherFortressPieces.PieceWeight`)
// ---------------------------------------------------------------------------

/// `NetherFortressPieces.PieceWeight.pieceClass`: the classes of
/// `BRIDGE_PIECE_WEIGHTS` and `CASTLE_PIECE_WEIGHTS`
/// (`NetherFortressPieces`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PieceClass {
    BridgeStraight,
    BridgeCrossing,
    RoomCrossing,
    StairsRoom,
    MonsterThrone,
    CastleEntrance,
    CastleSmallCorridor,
    CastleSmallCorridorCrossing,
    CastleSmallCorridorRightTurn,
    CastleSmallCorridorLeftTurn,
    CastleCorridorStairs,
    CastleCorridorTBalcony,
    CastleStalkRoom,
}

/// `NetherFortressPieces.PieceWeight` (`NetherFortressPieces`).
#[derive(Clone, Copy, Debug)]
struct PieceWeight {
    class: PieceClass,
    weight: i32,
    place_count: i32,
    max_place_count: i32,
    allow_in_row: bool,
}

impl PieceWeight {
    const fn new(
        class: PieceClass,
        weight: i32,
        max_place_count: i32,
        allow_in_row: bool,
    ) -> Self {
        Self {
            class,
            weight,
            place_count: 0,
            max_place_count,
            allow_in_row,
        }
    }

    /// `PieceWeight.doPlace` / `PieceWeight.isValid`
    /// (`NetherFortressPieces`).
    fn do_place(&self) -> bool {
        self.max_place_count == 0 || self.place_count < self.max_place_count
    }
}

/// `NetherFortressPieces.BRIDGE_PIECE_WEIGHTS` (`NetherFortressPieces`).
const BRIDGE_PIECE_WEIGHTS: [PieceWeight; 6] = [
    PieceWeight::new(PieceClass::BridgeStraight, 30, 0, true),
    PieceWeight::new(PieceClass::BridgeCrossing, 10, 4, false),
    PieceWeight::new(PieceClass::RoomCrossing, 10, 4, false),
    PieceWeight::new(PieceClass::StairsRoom, 10, 3, false),
    PieceWeight::new(PieceClass::MonsterThrone, 5, 2, false),
    PieceWeight::new(PieceClass::CastleEntrance, 5, 1, false),
];

/// `NetherFortressPieces.CASTLE_PIECE_WEIGHTS` (`NetherFortressPieces`).
const CASTLE_PIECE_WEIGHTS: [PieceWeight; 7] = [
    PieceWeight::new(PieceClass::CastleSmallCorridor, 25, 0, true),
    PieceWeight::new(PieceClass::CastleSmallCorridorCrossing, 15, 5, false),
    PieceWeight::new(PieceClass::CastleSmallCorridorRightTurn, 5, 10, false),
    PieceWeight::new(PieceClass::CastleSmallCorridorLeftTurn, 5, 10, false),
    PieceWeight::new(PieceClass::CastleCorridorStairs, 10, 3, true),
    PieceWeight::new(PieceClass::CastleCorridorTBalcony, 7, 2, false),
    PieceWeight::new(PieceClass::CastleStalkRoom, 5, 2, false),
];

// ---------------------------------------------------------------------------
// The generation state (vanilla's `StartPiece` state + the piece list)
// ---------------------------------------------------------------------------

/// The pieces' `addChildren` bodies need the concrete generation state; see
/// the module docs for why the public `add_children` is not used.
trait FortressPiece: StructurePiece {
    /// `NetherBridgePiece.addChildren` (`NetherFortressPieces`
    /// et al).
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom);

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece>;
}

/// The generation-wide state: the piece list (vanilla's
/// `StructurePiecesBuilder` + `StructurePieceAccessor`), the start piece's
/// pending-children queue and weight table, and its previous piece.
struct FortressGen {
    /// Every piece in creation order; `None` while a piece is lifted out to
    /// expand its own children.
    pieces: Vec<Option<Box<dyn FortressPiece>>>,
    /// Mirror of `pieces`' bounding boxes for `findCollisionPiece`. Kept
    /// separately because the expanding piece is lifted out of `pieces` but
    /// vanilla's collision scan still sees it.
    boxes: Vec<BoundingBox>,
    /// `StartPiece.pendingChildren`, as indices into `pieces`.
    pending: Vec<usize>,
    /// All weights (bridges first, then castles); `placeCount` is per
    /// generation because `StartPiece`'s constructor resets it.
    weights: Vec<PieceWeight>,
    /// `StartPiece.availableBridgePieces` / `availableCastlePieces`, as
    /// indices into `weights`.
    available_bridge: Vec<usize>,
    available_castle: Vec<usize>,
    /// `StartPiece.previousPiece`.
    previous_piece: Option<usize>,
    /// `startPiece.getBoundingBox()` for the 112-block limit.
    start_bb: BoundingBox,
}

impl FortressGen {
    fn new() -> Self {
        let mut weights = Vec::with_capacity(13);
        let mut available_bridge = Vec::with_capacity(6);
        let mut available_castle = Vec::with_capacity(7);
        for weight in BRIDGE_PIECE_WEIGHTS {
            available_bridge.push(weights.len());
            weights.push(weight);
        }
        for weight in CASTLE_PIECE_WEIGHTS {
            available_castle.push(weights.len());
            weights.push(weight);
        }
        Self {
            pieces: Vec::new(),
            boxes: Vec::new(),
            pending: Vec::new(),
            weights,
            available_bridge,
            available_castle,
            previous_piece: None,
            start_bb: BoundingBox::new(0, 0, 0, 0, 0, 0),
        }
    }

    /// `StructurePiecesBuilder.addPiece` (`StructurePiecesBuilder`).
    fn add_piece(&mut self, piece: Box<dyn FortressPiece>) -> usize {
        let idx = self.pieces.len();
        self.boxes.push(*piece.get_bounding_box());
        self.pieces.push(Some(piece));
        idx
    }

    /// `StructurePieceAccessor.findCollisionPiece` (`StructurePiece`).
    fn find_collision(&self, box_: &BoundingBox) -> bool {
        self.boxes.iter().any(|bb| bb.intersects(box_))
    }

    /// The body of the vanilla pending-children loop
    /// (`NetherFortressStructure`): take the piece out of the list
    /// long enough to run its `addChildren` against the same list.
    fn expand(&mut self, index: usize, random: &mut WorldgenRandom) {
        let piece = self.pieces[index]
            .take()
            .expect("piece is only lifted out while expanding");
        piece.gen_children(self, random);
        self.pieces[index] = Some(piece);
    }

    /// `start.pendingChildren.remove(random.nextInt(size))`
    /// (`NetherFortressStructure`).
    fn next_pending(&mut self, random: &mut WorldgenRandom) -> Option<usize> {
        if self.pending.is_empty() {
            return None;
        }
        let pos = random.next_int_bound(self.pending.len() as i32) as usize;
        Some(self.pending.remove(pos))
    }

    fn available(&self, is_castle: bool) -> &[usize] {
        if is_castle {
            &self.available_castle
        } else {
            &self.available_bridge
        }
    }
}

/// `NetherBridgePiece.updatePieceWeight` (`NetherFortressPieces`).
fn update_piece_weight(gen_ctx: &FortressGen, is_castle: bool) -> i32 {
    let mut has_any_pieces = false;
    let mut total_weight = 0;
    for &index in gen_ctx.available(is_castle) {
        let weight = &gen_ctx.weights[index];
        if weight.max_place_count > 0 && weight.place_count < weight.max_place_count {
            has_any_pieces = true;
        }
        total_weight += weight.weight;
    }
    if has_any_pieces {
        total_weight
    } else {
        -1
    }
}

/// `NetherBridgePiece.isOkBox` (`NetherFortressPieces`).
fn is_ok_box(bb: &BoundingBox) -> bool {
    bb.min_y > 10
}

/// `NetherFortressPieces.findAndCreateBridgePieceFactory`
/// (`NetherFortressPieces`): dispatch on the weight's piece class.
#[allow(clippy::too_many_arguments)]
fn find_and_create_bridge_piece_factory(
    class: PieceClass,
    gen_ctx: &FortressGen,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<Box<dyn FortressPiece>> {
    match class {
        PieceClass::BridgeStraight => {
            BridgeStraight::create_piece(gen_ctx, random, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::BridgeCrossing => {
            BridgeCrossing::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::RoomCrossing => {
            RoomCrossing::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::StairsRoom => {
            StairsRoom::create_piece(gen_ctx, foot_x, foot_y, foot_z, depth, direction)
        }
        PieceClass::MonsterThrone => {
            MonsterThrone::create_piece(gen_ctx, foot_x, foot_y, foot_z, depth, direction)
        }
        PieceClass::CastleEntrance => {
            CastleEntrance::create_piece(gen_ctx, random, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::CastleSmallCorridor => {
            CastleSmallCorridorPiece::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::CastleSmallCorridorRightTurn => CastleSmallCorridorRightTurnPiece::create_piece(
            gen_ctx, random, foot_x, foot_y, foot_z, direction, depth,
        ),
        PieceClass::CastleSmallCorridorLeftTurn => CastleSmallCorridorLeftTurnPiece::create_piece(
            gen_ctx, random, foot_x, foot_y, foot_z, direction, depth,
        ),
        PieceClass::CastleCorridorStairs => {
            CastleCorridorStairsPiece::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::CastleCorridorTBalcony => {
            CastleCorridorTBalconyPiece::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::CastleSmallCorridorCrossing => {
            CastleSmallCorridorCrossingPiece::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
        PieceClass::CastleStalkRoom => {
            CastleStalkRoom::create_piece(gen_ctx, foot_x, foot_y, foot_z, direction, depth)
        }
    }
}

/// `NetherBridgePiece.generatePiece` (`NetherFortressPieces`).
#[allow(clippy::too_many_arguments)]
fn generate_piece(
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
    is_castle: bool,
) -> Option<Box<dyn FortressPiece>> {
    let total_weight = update_piece_weight(gen_ctx, is_castle);
    // `boolean doStuff = totalWeight > 0 && depth <= 30`.
    let do_stuff = total_weight > 0 && depth <= MAX_DEPTH;
    let mut num_attempts = 0;
    while num_attempts < 5 && do_stuff {
        num_attempts += 1;
        let mut weight_selection = random.next_int_bound(total_weight);
        // The list length is stable: a weight is only removed right before
        // the loop returns.
        let list_len = gen_ctx.available(is_castle).len();
        for slot in 0..list_len {
            let piece_index = gen_ctx.available(is_castle)[slot];
            let weight = gen_ctx.weights[piece_index];
            weight_selection -= weight.weight;
            if weight_selection < 0 {
                // `!piece.doPlace(depth) || piece == startPiece.previousPiece && !piece.allowInRow`.
                if !weight.do_place()
                    || (gen_ctx.previous_piece == Some(piece_index) && !weight.allow_in_row)
                {
                    break;
                }
                let piece = find_and_create_bridge_piece_factory(
                    weight.class, gen_ctx, random, foot_x, foot_y, foot_z, direction, depth,
                );
                if let Some(piece) = piece {
                    gen_ctx.weights[piece_index].place_count += 1;
                    gen_ctx.previous_piece = Some(piece_index);
                    if !gen_ctx.weights[piece_index].do_place() {
                        let available = if is_castle {
                            &mut gen_ctx.available_castle
                        } else {
                            &mut gen_ctx.available_bridge
                        };
                        available.retain(|&i| i != piece_index);
                    }
                    return Some(piece);
                }
            }
        }
    }
    BridgeEndFiller::create_piece(gen_ctx, random, foot_x, foot_y, foot_z, direction, depth)
}

/// `NetherBridgePiece.generateAndAddPiece`
/// (`NetherFortressPieces`).
#[allow(clippy::too_many_arguments)]
fn generate_and_add_piece(
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
    is_castle: bool,
) {
    if (foot_x - gen_ctx.start_bb.min_x).abs() <= MAX_DISTANCE
        && (foot_z - gen_ctx.start_bb.min_z).abs() <= MAX_DISTANCE
    {
        let new_piece =
            generate_piece(gen_ctx, random, foot_x, foot_y, foot_z, direction, depth + 1, is_castle);
        if let Some(piece) = new_piece {
            let index = gen_ctx.add_piece(piece);
            // `startPiece.pendingChildren.add(newPiece)`.
            gen_ctx.pending.push(index);
        }
    } else {
        // Vanilla returns the out-of-range `BridgeEndFiller` without adding it
        // to the accessor or the pending list; the RNG draw its constructor
        // makes still happens, so the piece is built and dropped.
        let _ = BridgeEndFiller::create_piece(gen_ctx, random, foot_x, foot_y, foot_z, direction, depth);
    }
}

/// `NetherBridgePiece.generateChildForward`
/// (`NetherFortressPieces`).
fn generate_child_forward(
    piece: &dyn FortressPiece,
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
    x_off: i32,
    y_off: i32,
    is_castle: bool,
) {
    let Some(orientation) = piece.get_orientation() else {
        return;
    };
    let bb = *piece.get_bounding_box();
    let depth = piece.get_gen_depth();
    match orientation {
        Direction::North => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x + x_off,
            bb.min_y + y_off,
            bb.min_z - 1,
            orientation,
            depth,
            is_castle,
        ),
        Direction::South => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x + x_off,
            bb.min_y + y_off,
            bb.max_z + 1,
            orientation,
            depth,
            is_castle,
        ),
        Direction::West => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x - 1,
            bb.min_y + y_off,
            bb.min_z + x_off,
            orientation,
            depth,
            is_castle,
        ),
        Direction::East => generate_and_add_piece(
            gen_ctx,
            random,
            bb.max_x + 1,
            bb.min_y + y_off,
            bb.min_z + x_off,
            orientation,
            depth,
            is_castle,
        ),
        // Vanilla only handles the four horizontal directions.
        _ => {}
    }
}

/// `NetherBridgePiece.generateChildLeft`
/// (`NetherFortressPieces`).
fn generate_child_left(
    piece: &dyn FortressPiece,
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
    y_off: i32,
    z_off: i32,
    is_castle: bool,
) {
    let Some(orientation) = piece.get_orientation() else {
        return;
    };
    let bb = *piece.get_bounding_box();
    let depth = piece.get_gen_depth();
    match orientation {
        Direction::North | Direction::South => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x - 1,
            bb.min_y + y_off,
            bb.min_z + z_off,
            Direction::West,
            depth,
            is_castle,
        ),
        Direction::West | Direction::East => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x + z_off,
            bb.min_y + y_off,
            bb.min_z - 1,
            Direction::North,
            depth,
            is_castle,
        ),
        _ => {}
    }
}

/// `NetherBridgePiece.generateChildRight`
/// (`NetherFortressPieces`).
fn generate_child_right(
    piece: &dyn FortressPiece,
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
    y_off: i32,
    z_off: i32,
    is_castle: bool,
) {
    let Some(orientation) = piece.get_orientation() else {
        return;
    };
    let bb = *piece.get_bounding_box();
    let depth = piece.get_gen_depth();
    match orientation {
        Direction::North | Direction::South => generate_and_add_piece(
            gen_ctx,
            random,
            bb.max_x + 1,
            bb.min_y + y_off,
            bb.min_z + z_off,
            Direction::East,
            depth,
            is_castle,
        ),
        Direction::West | Direction::East => generate_and_add_piece(
            gen_ctx,
            random,
            bb.min_x + z_off,
            bb.min_y + y_off,
            bb.max_z + 1,
            Direction::South,
            depth,
            is_castle,
        ),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// BridgeCrossing / StartPiece shared bodies
// ---------------------------------------------------------------------------

/// `BridgeCrossing.addChildren` (`NetherFortressPieces`).
fn bridge_crossing_gen_children(
    piece: &dyn FortressPiece,
    gen_ctx: &mut FortressGen,
    random: &mut WorldgenRandom,
) {
    generate_child_forward(piece, gen_ctx, random, 8, 3, false);
    generate_child_left(piece, gen_ctx, random, 3, 8, false);
    generate_child_right(piece, gen_ctx, random, 3, 8, false);
}

/// `BridgeCrossing.postProcess` (`NetherFortressPieces`).
fn bridge_crossing_post_process(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
) {
    bricks(state, level, chunk_bb, 7, 3, 0, 11, 4, 18);
    bricks(state, level, chunk_bb, 0, 3, 7, 18, 4, 11);
    air_box(state, level, chunk_bb, 8, 5, 0, 10, 7, 18);
    air_box(state, level, chunk_bb, 0, 5, 8, 18, 7, 10);
    bricks(state, level, chunk_bb, 7, 5, 0, 7, 5, 7);
    bricks(state, level, chunk_bb, 7, 5, 11, 7, 5, 18);
    bricks(state, level, chunk_bb, 11, 5, 0, 11, 5, 7);
    bricks(state, level, chunk_bb, 11, 5, 11, 11, 5, 18);
    bricks(state, level, chunk_bb, 0, 5, 7, 7, 5, 7);
    bricks(state, level, chunk_bb, 11, 5, 7, 18, 5, 7);
    bricks(state, level, chunk_bb, 0, 5, 11, 7, 5, 11);
    bricks(state, level, chunk_bb, 11, 5, 11, 18, 5, 11);
    bricks(state, level, chunk_bb, 7, 2, 0, 11, 2, 5);
    bricks(state, level, chunk_bb, 7, 2, 13, 11, 2, 18);
    bricks(state, level, chunk_bb, 7, 0, 0, 11, 1, 3);
    bricks(state, level, chunk_bb, 7, 0, 15, 11, 1, 18);
    for x in 7..=11 {
        for z in 0..=2 {
            column_down(state, level, x, z, chunk_bb);
            column_down(state, level, x, 18 - z, chunk_bb);
        }
    }
    bricks(state, level, chunk_bb, 0, 2, 7, 5, 2, 11);
    bricks(state, level, chunk_bb, 13, 2, 7, 18, 2, 11);
    bricks(state, level, chunk_bb, 0, 0, 7, 3, 1, 11);
    bricks(state, level, chunk_bb, 15, 0, 7, 18, 1, 11);
    for x in 0..=2 {
        for z in 7..=11 {
            column_down(state, level, x, z, chunk_bb);
            column_down(state, level, 18 - x, z, chunk_bb);
        }
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.BridgeCrossing` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct BridgeCrossing {
    state: PieceState,
}

impl BridgeCrossing {
    /// `BridgeCrossing(int genDepth, BoundingBox, Direction)`
    /// (`NetherFortressPieces`).
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `BridgeCrossing.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -8, -3, 0, 19, 10, 19, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for BridgeCrossing {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeBCr"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        bridge_crossing_post_process(&self.state, level, chunk_bb);
    }
}

impl FortressPiece for BridgeCrossing {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        bridge_crossing_gen_children(self, gen_ctx, random);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.BridgeStraight` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct BridgeStraight {
    state: PieceState,
}

impl BridgeStraight {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `BridgeStraight.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        _random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -3, 0, 5, 10, 19, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for BridgeStraight {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeBS"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 3, 0, 4, 4, 18);
        air_box(state, level, chunk_bb, 1, 5, 0, 3, 7, 18);
        bricks(state, level, chunk_bb, 0, 5, 0, 0, 5, 18);
        bricks(state, level, chunk_bb, 4, 5, 0, 4, 5, 18);
        bricks(state, level, chunk_bb, 0, 2, 0, 4, 2, 5);
        bricks(state, level, chunk_bb, 0, 2, 13, 4, 2, 18);
        bricks(state, level, chunk_bb, 0, 0, 0, 4, 1, 3);
        bricks(state, level, chunk_bb, 0, 0, 15, 4, 1, 18);
        for x in 0..=4 {
            for z in 0..=2 {
                column_down(state, level, x, z, chunk_bb);
                column_down(state, level, x, 18 - z, chunk_bb);
            }
        }
        let nse = nse_fence();
        let nsw = nsw_fence();
        gen_box(state, level, chunk_bb, 0, 1, 1, 0, 4, 1, nse, nse);
        gen_box(state, level, chunk_bb, 0, 3, 4, 0, 4, 4, nse, nse);
        gen_box(state, level, chunk_bb, 0, 3, 14, 0, 4, 14, nse, nse);
        gen_box(state, level, chunk_bb, 0, 1, 17, 0, 4, 17, nse, nse);
        gen_box(state, level, chunk_bb, 4, 1, 1, 4, 4, 1, nsw, nsw);
        gen_box(state, level, chunk_bb, 4, 3, 4, 4, 4, 4, nsw, nsw);
        gen_box(state, level, chunk_bb, 4, 3, 14, 4, 4, 14, nsw, nsw);
        gen_box(state, level, chunk_bb, 4, 1, 17, 4, 4, 17, nsw, nsw);
    }
}

impl FortressPiece for BridgeStraight {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 1, 3, false);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.BridgeEndFiller` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct BridgeEndFiller {
    state: PieceState,
    self_seed: i32,
}

impl BridgeEndFiller {
    /// `BridgeEndFiller(int genDepth, RandomSource, BoundingBox, Direction)`
    /// (`NetherFortressPieces`).
    fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
            self_seed: random.next_int(),
        }
    }

    /// `BridgeEndFiller.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -3, 0, 5, 10, 8, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, random, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for BridgeEndFiller {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeBEF"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        // `RandomSource.createThreadLocalInstance(this.selfSeed)`.
        let mut self_random =
            RandomSource::SingleThreaded(SingleThreadedRandomSource::new(self.self_seed as i64));
        for x in 0..=4 {
            for y in 3..=4 {
                let z = self_random.next_int_bound(8);
                bricks(state, level, chunk_bb, x, y, 0, x, y, z);
            }
        }
        let z = self_random.next_int_bound(8);
        bricks(state, level, chunk_bb, 0, 5, 0, 0, 5, z);
        let z = self_random.next_int_bound(8);
        bricks(state, level, chunk_bb, 4, 5, 0, 4, 5, z);
        for x in 0..=4 {
            let zx = self_random.next_int_bound(5);
            bricks(state, level, chunk_bb, x, 2, 0, x, 2, zx);
        }
        for x in 0..=4 {
            for y in 0..=1 {
                let zx = self_random.next_int_bound(3);
                bricks(state, level, chunk_bb, x, y, 0, x, y, zx);
            }
        }
    }
}

impl FortressPiece for BridgeEndFiller {
    fn gen_children(&self, _gen_ctx: &mut FortressGen, _random: &mut WorldgenRandom) {}
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.RoomCrossing` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct RoomCrossing {
    state: PieceState,
}

impl RoomCrossing {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `RoomCrossing.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -2, 0, 0, 7, 9, 7, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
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
    fn get_type_name(&self) -> &'static str {
        "NeRC"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 6, 1, 6);
        air_box(state, level, chunk_bb, 0, 2, 0, 6, 7, 6);
        bricks(state, level, chunk_bb, 0, 2, 0, 1, 6, 0);
        bricks(state, level, chunk_bb, 0, 2, 6, 1, 6, 6);
        bricks(state, level, chunk_bb, 5, 2, 0, 6, 6, 0);
        bricks(state, level, chunk_bb, 5, 2, 6, 6, 6, 6);
        bricks(state, level, chunk_bb, 0, 2, 0, 0, 6, 1);
        bricks(state, level, chunk_bb, 0, 2, 5, 0, 6, 6);
        bricks(state, level, chunk_bb, 6, 2, 0, 6, 6, 1);
        bricks(state, level, chunk_bb, 6, 2, 5, 6, 6, 6);
        let we = we_fence();
        let ns = ns_fence();
        bricks(state, level, chunk_bb, 2, 6, 0, 4, 6, 0);
        gen_box(state, level, chunk_bb, 2, 5, 0, 4, 5, 0, we, we);
        bricks(state, level, chunk_bb, 2, 6, 6, 4, 6, 6);
        gen_box(state, level, chunk_bb, 2, 5, 6, 4, 5, 6, we, we);
        bricks(state, level, chunk_bb, 0, 6, 2, 0, 6, 4);
        gen_box(state, level, chunk_bb, 0, 5, 2, 0, 5, 4, ns, ns);
        bricks(state, level, chunk_bb, 6, 6, 2, 6, 6, 4);
        gen_box(state, level, chunk_bb, 6, 5, 2, 6, 5, 4, ns, ns);
        for x in 0..=6 {
            for z in 0..=6 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for RoomCrossing {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 2, 0, false);
        generate_child_left(self, gen_ctx, random, 0, 2, false);
        generate_child_right(self, gen_ctx, random, 0, 2, false);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.StairsRoom` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct StairsRoom {
    state: PieceState,
}

impl StairsRoom {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `StairsRoom.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        depth: i32,
        direction: Direction,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -2, 0, 0, 7, 11, 7, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for StairsRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeSR"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 6, 1, 6);
        air_box(state, level, chunk_bb, 0, 2, 0, 6, 10, 6);
        bricks(state, level, chunk_bb, 0, 2, 0, 1, 8, 0);
        bricks(state, level, chunk_bb, 5, 2, 0, 6, 8, 0);
        bricks(state, level, chunk_bb, 0, 2, 1, 0, 8, 6);
        bricks(state, level, chunk_bb, 6, 2, 1, 6, 8, 6);
        bricks(state, level, chunk_bb, 1, 2, 6, 5, 8, 6);
        let we = we_fence();
        let ns = ns_fence();
        gen_box(state, level, chunk_bb, 0, 3, 2, 0, 5, 4, ns, ns);
        gen_box(state, level, chunk_bb, 6, 3, 2, 6, 5, 2, ns, ns);
        gen_box(state, level, chunk_bb, 6, 3, 4, 6, 5, 4, ns, ns);
        place(state, level, nether_bricks(), 5, 2, 5, chunk_bb);
        bricks(state, level, chunk_bb, 4, 2, 5, 4, 3, 5);
        bricks(state, level, chunk_bb, 3, 2, 5, 3, 4, 5);
        bricks(state, level, chunk_bb, 2, 2, 5, 2, 5, 5);
        bricks(state, level, chunk_bb, 1, 2, 5, 1, 6, 5);
        bricks(state, level, chunk_bb, 1, 7, 1, 5, 7, 4);
        air_box(state, level, chunk_bb, 6, 8, 2, 6, 8, 4);
        bricks(state, level, chunk_bb, 2, 6, 0, 4, 8, 0);
        gen_box(state, level, chunk_bb, 2, 5, 0, 4, 5, 0, we, we);
        for x in 0..=6 {
            for z in 0..=6 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for StairsRoom {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_right(self, gen_ctx, random, 6, 2, false);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.MonsterThrone` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct MonsterThrone {
    state: PieceState,
    has_placed_spawner: Cell<bool>,
}

impl MonsterThrone {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
            has_placed_spawner: Cell::new(false),
        }
    }

    /// `MonsterThrone.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        depth: i32,
        direction: Direction,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -2, 0, 0, 7, 8, 9, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for MonsterThrone {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeMT"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        air_box(state, level, chunk_bb, 0, 2, 0, 6, 7, 7);
        bricks(state, level, chunk_bb, 1, 0, 0, 5, 1, 7);
        bricks(state, level, chunk_bb, 1, 2, 1, 5, 2, 7);
        bricks(state, level, chunk_bb, 1, 3, 2, 5, 3, 7);
        bricks(state, level, chunk_bb, 1, 4, 3, 5, 4, 7);
        bricks(state, level, chunk_bb, 1, 2, 0, 1, 4, 2);
        bricks(state, level, chunk_bb, 5, 2, 0, 5, 4, 2);
        bricks(state, level, chunk_bb, 1, 5, 2, 1, 5, 3);
        bricks(state, level, chunk_bb, 5, 5, 2, 5, 5, 3);
        bricks(state, level, chunk_bb, 0, 5, 3, 0, 5, 8);
        bricks(state, level, chunk_bb, 6, 5, 3, 6, 5, 8);
        bricks(state, level, chunk_bb, 1, 5, 8, 5, 5, 8);
        let we = we_fence();
        let ns = ns_fence();
        place(state, level, west_fence(), 1, 6, 3, chunk_bb);
        place(state, level, east_fence(), 5, 6, 3, chunk_bb);
        place(state, level, ne_fence(), 0, 6, 3, chunk_bb);
        place(state, level, nw_fence(), 6, 6, 3, chunk_bb);
        gen_box(state, level, chunk_bb, 0, 6, 4, 0, 6, 7, ns, ns);
        gen_box(state, level, chunk_bb, 6, 6, 4, 6, 6, 7, ns, ns);
        place(state, level, se_fence(), 0, 6, 8, chunk_bb);
        place(state, level, sw_fence(), 6, 6, 8, chunk_bb);
        gen_box(state, level, chunk_bb, 1, 6, 8, 5, 6, 8, we, we);
        place(state, level, east_fence(), 1, 7, 8, chunk_bb);
        gen_box(state, level, chunk_bb, 2, 7, 8, 4, 7, 8, we, we);
        place(state, level, west_fence(), 5, 7, 8, chunk_bb);
        place(state, level, east_fence(), 2, 8, 8, chunk_bb);
        place(state, level, we, 3, 8, 8, chunk_bb);
        place(state, level, west_fence(), 4, 8, 8, chunk_bb);
        if !self.has_placed_spawner.get() {
            let pos = self.world_pos(3, 5, 5);
            if chunk_bb.is_inside_pos(pos) {
                self.has_placed_spawner.set(true);
                level.set_block_state(pos, block("minecraft:spawner").default_state());
                // `BaseSpawner.setEntityId(EntityType.BLAZE, random)`
                // (`NetherFortressPieces`); the vanilla `random`
                // argument only feeds the weighted-list draw, which is empty for
                // a freshly placed spawner.
                set_spawner_entity_id(level, pos, "minecraft:blaze");
            }
        }
        for x in 0..=6 {
            for z in 0..=6 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for MonsterThrone {
    fn gen_children(&self, _gen_ctx: &mut FortressGen, _random: &mut WorldgenRandom) {}
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleEntrance` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleEntrance {
    state: PieceState,
}

impl CastleEntrance {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleEntrance.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        _random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -5, -3, 0, 13, 14, 13, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleEntrance {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeCE"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 3, 0, 12, 4, 12);
        air_box(state, level, chunk_bb, 0, 5, 0, 12, 13, 12);
        bricks(state, level, chunk_bb, 0, 5, 0, 1, 12, 12);
        bricks(state, level, chunk_bb, 11, 5, 0, 12, 12, 12);
        bricks(state, level, chunk_bb, 2, 5, 11, 4, 12, 12);
        bricks(state, level, chunk_bb, 8, 5, 11, 10, 12, 12);
        bricks(state, level, chunk_bb, 5, 9, 11, 7, 12, 12);
        bricks(state, level, chunk_bb, 2, 5, 0, 4, 12, 1);
        bricks(state, level, chunk_bb, 8, 5, 0, 10, 12, 1);
        bricks(state, level, chunk_bb, 5, 9, 0, 7, 12, 1);
        bricks(state, level, chunk_bb, 2, 11, 2, 10, 12, 10);
        gen_box(state, level, chunk_bb, 5, 8, 0, 7, 8, 0, plain_fence(), plain_fence());
        let we = we_fence();
        let ns = ns_fence();
        for i in (1..=11).step_by(2) {
            gen_box(state, level, chunk_bb, i, 10, 0, i, 11, 0, we, we);
            gen_box(state, level, chunk_bb, i, 10, 12, i, 11, 12, we, we);
            gen_box(state, level, chunk_bb, 0, 10, i, 0, 11, i, ns, ns);
            gen_box(state, level, chunk_bb, 12, 10, i, 12, 11, i, ns, ns);
            place(state, level, nether_bricks(), i, 13, 0, chunk_bb);
            place(state, level, nether_bricks(), i, 13, 12, chunk_bb);
            place(state, level, nether_bricks(), 0, 13, i, chunk_bb);
            place(state, level, nether_bricks(), 12, 13, i, chunk_bb);
            if i != 11 {
                place(state, level, we, i + 1, 13, 0, chunk_bb);
                place(state, level, we, i + 1, 13, 12, chunk_bb);
                place(state, level, ns, 0, 13, i + 1, chunk_bb);
                place(state, level, ns, 12, 13, i + 1, chunk_bb);
            }
        }
        place(state, level, ne_fence(), 0, 13, 0, chunk_bb);
        place(state, level, se_fence(), 0, 13, 12, chunk_bb);
        place(state, level, sw_fence(), 12, 13, 12, chunk_bb);
        place(state, level, nw_fence(), 12, 13, 0, chunk_bb);
        for z in (3..=9).step_by(2) {
            gen_box(state, level, chunk_bb, 1, 7, z, 1, 8, z, nsw_fence(), nsw_fence());
            gen_box(state, level, chunk_bb, 11, 7, z, 11, 8, z, nse_fence(), nse_fence());
        }
        bricks(state, level, chunk_bb, 4, 2, 0, 8, 2, 12);
        bricks(state, level, chunk_bb, 0, 2, 4, 12, 2, 8);
        bricks(state, level, chunk_bb, 4, 0, 0, 8, 1, 3);
        bricks(state, level, chunk_bb, 4, 0, 9, 8, 1, 12);
        bricks(state, level, chunk_bb, 0, 0, 4, 3, 1, 8);
        bricks(state, level, chunk_bb, 9, 0, 4, 12, 1, 8);
        for x in 4..=8 {
            for z in 0..=2 {
                column_down(state, level, x, z, chunk_bb);
                column_down(state, level, x, 12 - z, chunk_bb);
            }
        }
        for x in 0..=2 {
            for z in 4..=8 {
                column_down(state, level, x, z, chunk_bb);
                column_down(state, level, 12 - x, z, chunk_bb);
            }
        }
        bricks(state, level, chunk_bb, 5, 5, 5, 7, 5, 7);
        air_box(state, level, chunk_bb, 6, 1, 6, 6, 4, 6);
        place(state, level, nether_bricks(), 6, 0, 6, chunk_bb);
        place(state, level, block("minecraft:lava").default_state(), 6, 5, 6, chunk_bb);
        // `level.scheduleTick(getWorldPos(6, 5, 6), Fluids.LAVA, 0)`
        // (`NetherFortressPieces`) is a no-op duplicate here: the
        // lava `placeBlock` above already schedules the fluid tick.
    }
}

impl FortressPiece for CastleEntrance {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 5, 3, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleCorridorStairsPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleCorridorStairsPiece {
    state: PieceState,
}

impl CastleCorridorStairsPiece {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleCorridorStairsPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, -7, 0, 5, 14, 10, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleCorridorStairsPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeCCS"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        let stairs = stairs_facing(Direction::South);
        let ns = ns_fence();
        for step in 0..=9 {
            let floor = (7 - step).max(1);
            let roof = (floor + 5).max(14 - step).min(13);
            let z = step;
            bricks(state, level, chunk_bb, 0, 0, z, 4, floor, z);
            air_box(state, level, chunk_bb, 1, floor + 1, z, 3, roof - 1, z);
            if step <= 6 {
                place(state, level, stairs, 1, floor + 1, z, chunk_bb);
                place(state, level, stairs, 2, floor + 1, z, chunk_bb);
                place(state, level, stairs, 3, floor + 1, z, chunk_bb);
            }
            bricks(state, level, chunk_bb, 0, roof, z, 4, roof, z);
            bricks(state, level, chunk_bb, 0, floor + 1, z, 0, roof - 1, z);
            bricks(state, level, chunk_bb, 4, floor + 1, z, 4, roof - 1, z);
            if step & 1 == 0 {
                gen_box(state, level, chunk_bb, 0, floor + 2, z, 0, floor + 3, z, ns, ns);
                gen_box(state, level, chunk_bb, 4, floor + 2, z, 4, floor + 3, z, ns, ns);
            }
            for x in 0..=4 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleCorridorStairsPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 1, 0, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleCorridorTBalconyPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleCorridorTBalconyPiece {
    state: PieceState,
}

impl CastleCorridorTBalconyPiece {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleCorridorTBalconyPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -3, 0, 0, 9, 7, 9, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleCorridorTBalconyPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeCTB"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        let ns = ns_fence();
        let we = we_fence();
        bricks(state, level, chunk_bb, 0, 0, 0, 8, 1, 8);
        air_box(state, level, chunk_bb, 0, 2, 0, 8, 5, 8);
        bricks(state, level, chunk_bb, 0, 6, 0, 8, 6, 5);
        bricks(state, level, chunk_bb, 0, 2, 0, 2, 5, 0);
        bricks(state, level, chunk_bb, 6, 2, 0, 8, 5, 0);
        gen_box(state, level, chunk_bb, 1, 3, 0, 1, 4, 0, we, we);
        gen_box(state, level, chunk_bb, 7, 3, 0, 7, 4, 0, we, we);
        bricks(state, level, chunk_bb, 0, 2, 4, 8, 2, 8);
        air_box(state, level, chunk_bb, 1, 1, 4, 2, 2, 4);
        air_box(state, level, chunk_bb, 6, 1, 4, 7, 2, 4);
        gen_box(state, level, chunk_bb, 1, 3, 8, 7, 3, 8, we, we);
        place(state, level, se_fence(), 0, 3, 8, chunk_bb);
        place(state, level, sw_fence(), 8, 3, 8, chunk_bb);
        gen_box(state, level, chunk_bb, 0, 3, 6, 0, 3, 7, ns, ns);
        gen_box(state, level, chunk_bb, 8, 3, 6, 8, 3, 7, ns, ns);
        bricks(state, level, chunk_bb, 0, 3, 4, 0, 5, 5);
        bricks(state, level, chunk_bb, 8, 3, 4, 8, 5, 5);
        bricks(state, level, chunk_bb, 1, 3, 5, 2, 5, 5);
        bricks(state, level, chunk_bb, 6, 3, 5, 7, 5, 5);
        gen_box(state, level, chunk_bb, 1, 4, 5, 1, 5, 5, we, we);
        gen_box(state, level, chunk_bb, 7, 4, 5, 7, 5, 5, we, we);
        for z in 0..=5 {
            for x in 0..=8 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleCorridorTBalconyPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        let mut z_off = 1;
        let orientation = self.get_orientation();
        if orientation == Some(Direction::West) || orientation == Some(Direction::North) {
            z_off = 5;
        }
        let left_is_castle = random.next_int_bound(8) > 0;
        generate_child_left(self, gen_ctx, random, 0, z_off, left_is_castle);
        let right_is_castle = random.next_int_bound(8) > 0;
        generate_child_right(self, gen_ctx, random, 0, z_off, right_is_castle);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleSmallCorridorCrossingPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleSmallCorridorCrossingPiece {
    state: PieceState,
}

impl CastleSmallCorridorCrossingPiece {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleSmallCorridorCrossingPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, 0, 0, 5, 7, 5, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleSmallCorridorCrossingPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeSCSC"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 4, 1, 4);
        air_box(state, level, chunk_bb, 0, 2, 0, 4, 5, 4);
        bricks(state, level, chunk_bb, 0, 2, 0, 0, 5, 0);
        bricks(state, level, chunk_bb, 4, 2, 0, 4, 5, 0);
        bricks(state, level, chunk_bb, 0, 2, 4, 0, 5, 4);
        bricks(state, level, chunk_bb, 4, 2, 4, 4, 5, 4);
        bricks(state, level, chunk_bb, 0, 6, 0, 4, 6, 4);
        for x in 0..=4 {
            for z in 0..=4 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleSmallCorridorCrossingPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 1, 0, true);
        generate_child_left(self, gen_ctx, random, 0, 1, true);
        generate_child_right(self, gen_ctx, random, 0, 1, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleSmallCorridorLeftTurnPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleSmallCorridorLeftTurnPiece {
    state: PieceState,
    is_needing_chest: Cell<bool>,
}

impl CastleSmallCorridorLeftTurnPiece {
    /// `CastleSmallCorridorLeftTurnPiece(int, RandomSource, BoundingBox, Direction)`
    /// (`NetherFortressPieces`).
    fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
            is_needing_chest: Cell::new(random.next_int_bound(3) == 0),
        }
    }

    /// `CastleSmallCorridorLeftTurnPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, 0, 0, 5, 7, 5, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, random, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleSmallCorridorLeftTurnPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeSCLT"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 4, 1, 4);
        air_box(state, level, chunk_bb, 0, 2, 0, 4, 5, 4);
        let we = we_fence();
        let ns = ns_fence();
        bricks(state, level, chunk_bb, 4, 2, 0, 4, 5, 4);
        gen_box(state, level, chunk_bb, 4, 3, 1, 4, 4, 1, ns, ns);
        gen_box(state, level, chunk_bb, 4, 3, 3, 4, 4, 3, ns, ns);
        bricks(state, level, chunk_bb, 0, 2, 0, 0, 5, 0);
        bricks(state, level, chunk_bb, 0, 2, 4, 3, 5, 4);
        gen_box(state, level, chunk_bb, 1, 3, 4, 1, 4, 4, we, we);
        gen_box(state, level, chunk_bb, 3, 3, 4, 3, 4, 4, we, we);
        if self.is_needing_chest.get() && chunk_bb.is_inside_pos(self.world_pos(3, 2, 3)) {
            self.is_needing_chest.set(false);
            create_chest(state, level, chunk_bb, random, 3, 2, 3, NETHER_BRIDGE);
        }
        bricks(state, level, chunk_bb, 0, 6, 0, 4, 6, 4);
        for x in 0..=4 {
            for z in 0..=4 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleSmallCorridorLeftTurnPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_left(self, gen_ctx, random, 0, 1, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleSmallCorridorPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleSmallCorridorPiece {
    state: PieceState,
}

impl CastleSmallCorridorPiece {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleSmallCorridorPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, 0, 0, 5, 7, 5, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleSmallCorridorPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeSC"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 4, 1, 4);
        air_box(state, level, chunk_bb, 0, 2, 0, 4, 5, 4);
        let ns = ns_fence();
        bricks(state, level, chunk_bb, 0, 2, 0, 0, 5, 4);
        bricks(state, level, chunk_bb, 4, 2, 0, 4, 5, 4);
        gen_box(state, level, chunk_bb, 0, 3, 1, 0, 4, 1, ns, ns);
        gen_box(state, level, chunk_bb, 0, 3, 3, 0, 4, 3, ns, ns);
        gen_box(state, level, chunk_bb, 4, 3, 1, 4, 4, 1, ns, ns);
        gen_box(state, level, chunk_bb, 4, 3, 3, 4, 4, 3, ns, ns);
        bricks(state, level, chunk_bb, 0, 6, 0, 4, 6, 4);
        for x in 0..=4 {
            for z in 0..=4 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleSmallCorridorPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 1, 0, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleSmallCorridorRightTurnPiece`
// (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleSmallCorridorRightTurnPiece {
    state: PieceState,
    is_needing_chest: Cell<bool>,
}

impl CastleSmallCorridorRightTurnPiece {
    /// `CastleSmallCorridorRightTurnPiece(int, RandomSource, BoundingBox, Direction)`
    /// (`NetherFortressPieces`).
    fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
    ) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
            is_needing_chest: Cell::new(random.next_int_bound(3) == 0),
        }
    }

    /// `CastleSmallCorridorRightTurnPiece.createPiece`
    /// (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -1, 0, 0, 5, 7, 5, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, random, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleSmallCorridorRightTurnPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeSCRT"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 0, 0, 4, 1, 4);
        air_box(state, level, chunk_bb, 0, 2, 0, 4, 5, 4);
        let we = we_fence();
        let ns = ns_fence();
        bricks(state, level, chunk_bb, 0, 2, 0, 0, 5, 4);
        gen_box(state, level, chunk_bb, 0, 3, 1, 0, 4, 1, ns, ns);
        gen_box(state, level, chunk_bb, 0, 3, 3, 0, 4, 3, ns, ns);
        bricks(state, level, chunk_bb, 4, 2, 0, 4, 5, 0);
        bricks(state, level, chunk_bb, 1, 2, 4, 4, 5, 4);
        gen_box(state, level, chunk_bb, 1, 3, 4, 1, 4, 4, we, we);
        gen_box(state, level, chunk_bb, 3, 3, 4, 3, 4, 4, we, we);
        if self.is_needing_chest.get() && chunk_bb.is_inside_pos(self.world_pos(1, 2, 3)) {
            self.is_needing_chest.set(false);
            create_chest(state, level, chunk_bb, random, 1, 2, 3, NETHER_BRIDGE);
        }
        bricks(state, level, chunk_bb, 0, 6, 0, 4, 6, 4);
        for x in 0..=4 {
            for z in 0..=4 {
                column_down(state, level, x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleSmallCorridorRightTurnPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_right(self, gen_ctx, random, 0, 1, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.CastleStalkRoom` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

struct CastleStalkRoom {
    state: PieceState,
}

impl CastleStalkRoom {
    fn new(gen_depth: i32, bounding_box: BoundingBox, direction: Direction) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box).with_orientation(Some(direction)),
        }
    }

    /// `CastleStalkRoom.createPiece` (`NetherFortressPieces`).
    fn create_piece(
        gen_ctx: &FortressGen,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
        depth: i32,
    ) -> Option<Box<dyn FortressPiece>> {
        let box_ = BoundingBox::orient_box(foot_x, foot_y, foot_z, -5, -3, 0, 13, 14, 13, direction);
        if is_ok_box(&box_) && !gen_ctx.find_collision(&box_) {
            Some(Box::new(Self::new(depth, box_, direction)))
        } else {
            None
        }
    }
}

impl StructurePiece for CastleStalkRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }
    fn get_type_name(&self) -> &'static str {
        "NeCSR"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let state = &self.state;
        bricks(state, level, chunk_bb, 0, 3, 0, 12, 4, 12);
        air_box(state, level, chunk_bb, 0, 5, 0, 12, 13, 12);
        bricks(state, level, chunk_bb, 0, 5, 0, 1, 12, 12);
        bricks(state, level, chunk_bb, 11, 5, 0, 12, 12, 12);
        bricks(state, level, chunk_bb, 2, 5, 11, 4, 12, 12);
        bricks(state, level, chunk_bb, 8, 5, 11, 10, 12, 12);
        bricks(state, level, chunk_bb, 5, 9, 11, 7, 12, 12);
        bricks(state, level, chunk_bb, 2, 5, 0, 4, 12, 1);
        bricks(state, level, chunk_bb, 8, 5, 0, 10, 12, 1);
        bricks(state, level, chunk_bb, 5, 9, 0, 7, 12, 1);
        bricks(state, level, chunk_bb, 2, 11, 2, 10, 12, 10);
        let we = we_fence();
        let ns = ns_fence();
        let nsw = nsw_fence();
        let nse = nse_fence();
        for i in (1..=11).step_by(2) {
            gen_box(state, level, chunk_bb, i, 10, 0, i, 11, 0, we, we);
            gen_box(state, level, chunk_bb, i, 10, 12, i, 11, 12, we, we);
            gen_box(state, level, chunk_bb, 0, 10, i, 0, 11, i, ns, ns);
            gen_box(state, level, chunk_bb, 12, 10, i, 12, 11, i, ns, ns);
            place(state, level, nether_bricks(), i, 13, 0, chunk_bb);
            place(state, level, nether_bricks(), i, 13, 12, chunk_bb);
            place(state, level, nether_bricks(), 0, 13, i, chunk_bb);
            place(state, level, nether_bricks(), 12, 13, i, chunk_bb);
            if i != 11 {
                place(state, level, we, i + 1, 13, 0, chunk_bb);
                place(state, level, we, i + 1, 13, 12, chunk_bb);
                place(state, level, ns, 0, 13, i + 1, chunk_bb);
                place(state, level, ns, 12, 13, i + 1, chunk_bb);
            }
        }
        place(state, level, ne_fence(), 0, 13, 0, chunk_bb);
        place(state, level, se_fence(), 0, 13, 12, chunk_bb);
        place(state, level, sw_fence(), 12, 13, 12, chunk_bb);
        place(state, level, nw_fence(), 12, 13, 0, chunk_bb);
        for z in (3..=9).step_by(2) {
            gen_box(state, level, chunk_bb, 1, 7, z, 1, 8, z, nsw, nsw);
            gen_box(state, level, chunk_bb, 11, 7, z, 11, 8, z, nse, nse);
        }
        let stairs = stairs_facing(Direction::North);
        for i in 0..=6 {
            let z = i + 4;
            for x in 5..=7 {
                place(state, level, stairs, x, 5 + i, z, chunk_bb);
            }
            if z >= 5 && z <= 8 {
                bricks(state, level, chunk_bb, 5, 5, z, 7, i + 4, z);
            } else if z >= 9 && z <= 10 {
                bricks(state, level, chunk_bb, 5, 8, z, 7, i + 4, z);
            }
            if i >= 1 {
                air_box(state, level, chunk_bb, 5, 6 + i, z, 7, 9 + i, z);
            }
        }
        for x in 5..=7 {
            place(state, level, stairs, x, 12, 11, chunk_bb);
        }
        gen_box(state, level, chunk_bb, 5, 6, 7, 5, 7, 7, nse, nse);
        gen_box(state, level, chunk_bb, 7, 6, 7, 7, 7, 7, nsw, nsw);
        air_box(state, level, chunk_bb, 5, 13, 12, 7, 13, 12);
        bricks(state, level, chunk_bb, 2, 5, 2, 3, 5, 3);
        bricks(state, level, chunk_bb, 2, 5, 9, 3, 5, 10);
        bricks(state, level, chunk_bb, 2, 5, 4, 2, 5, 8);
        bricks(state, level, chunk_bb, 9, 5, 2, 10, 5, 3);
        bricks(state, level, chunk_bb, 9, 5, 9, 10, 5, 10);
        bricks(state, level, chunk_bb, 10, 5, 4, 10, 5, 8);
        let east_stairs = stairs_facing(Direction::East);
        let west_stairs = stairs_facing(Direction::West);
        place(state, level, west_stairs, 4, 5, 2, chunk_bb);
        place(state, level, west_stairs, 4, 5, 3, chunk_bb);
        place(state, level, west_stairs, 4, 5, 9, chunk_bb);
        place(state, level, west_stairs, 4, 5, 10, chunk_bb);
        place(state, level, east_stairs, 8, 5, 2, chunk_bb);
        place(state, level, east_stairs, 8, 5, 3, chunk_bb);
        place(state, level, east_stairs, 8, 5, 9, chunk_bb);
        place(state, level, east_stairs, 8, 5, 10, chunk_bb);
        let soul_sand = block("minecraft:soul_sand").default_state();
        let nether_wart = block("minecraft:nether_wart").default_state();
        gen_box(state, level, chunk_bb, 3, 4, 4, 4, 4, 8, soul_sand, soul_sand);
        gen_box(state, level, chunk_bb, 8, 4, 4, 9, 4, 8, soul_sand, soul_sand);
        gen_box(state, level, chunk_bb, 3, 5, 4, 4, 5, 8, nether_wart, nether_wart);
        gen_box(state, level, chunk_bb, 8, 5, 4, 9, 5, 8, nether_wart, nether_wart);
        bricks(state, level, chunk_bb, 4, 2, 0, 8, 2, 12);
        bricks(state, level, chunk_bb, 0, 2, 4, 12, 2, 8);
        bricks(state, level, chunk_bb, 4, 0, 0, 8, 1, 3);
        bricks(state, level, chunk_bb, 4, 0, 9, 8, 1, 12);
        bricks(state, level, chunk_bb, 0, 0, 4, 3, 1, 8);
        bricks(state, level, chunk_bb, 9, 0, 4, 12, 1, 8);
        for x in 4..=8 {
            for z in 0..=2 {
                column_down(state, level, x, z, chunk_bb);
                column_down(state, level, x, 12 - z, chunk_bb);
            }
        }
        for x in 0..=2 {
            for z in 4..=8 {
                column_down(state, level, x, z, chunk_bb);
                column_down(state, level, 12 - x, z, chunk_bb);
            }
        }
    }
}

impl FortressPiece for CastleStalkRoom {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        generate_child_forward(self, gen_ctx, random, 5, 3, true);
        generate_child_forward(self, gen_ctx, random, 5, 11, true);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// `NetherFortressPieces.StartPiece` (`NetherFortressPieces`)
// ---------------------------------------------------------------------------

/// The generated `StartPiece` is built through the protected `BridgeCrossing`
/// constructor, so its piece type is `NETHER_FORTRESS_BRIDGE_CROSSING`
/// (`NetherFortressPieces`); the `CompoundTag` constructor uses
/// `NETHER_FORTRESS_START` for loaded pieces only.
struct StartPiece {
    state: PieceState,
}

impl StartPiece {
    /// `StartPiece(RandomSource, int west, int north)`
    /// (`NetherFortressPieces`): `super(west, north,
    /// getRandomHorizontalDirection(random))` and the weight-table reset, which
    /// this port performs in `FortressGen::new`.
    fn new(direction: Direction, west: i32, north: i32) -> Self {
        Self {
            state: PieceState::new(0, make_bounding_box(west, MAGIC_START_Y, north, direction, 19, 10, 19))
                .with_orientation(Some(direction)),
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
    fn get_type_name(&self) -> &'static str {
        "NeBCr"
    }
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        bridge_crossing_post_process(&self.state, level, chunk_bb);
    }
}

impl FortressPiece for StartPiece {
    fn gen_children(&self, gen_ctx: &mut FortressGen, random: &mut WorldgenRandom) {
        bridge_crossing_gen_children(self, gen_ctx, random);
    }
    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// The structure (`NetherFortressStructure`)
// ---------------------------------------------------------------------------

pub struct NetherFortressStructure;

/// `NetherFortressStructure.FORTRESS_ENEMIES`
/// (`NetherFortressStructure`): the nether fortress's own monster
/// spawn list, returned instead of the biome's (and instead of the structure's
/// `spawn_overrides`, which vanilla also ignores for this structure) whenever
/// `NaturalSpawner.isInNetherFortressBounds` holds.
///
/// Same entries, weights and counts as the fortress JSON's
/// `spawn_overrides.monster` block (`worldgen/structure/fortress.json`), which
/// vanilla keeps in both places.
static FORTRESS_ENEMIES: LazyLock<Box<[SpawnerData]>> = LazyLock::new(|| {
    fn entry(type_name: &str, min_count: i32, max_count: i32, weight: i32) -> SpawnerData {
        let type_id = mc_data::entity::EntityType::from_name(type_name)
            .unwrap_or_else(|| panic!("unknown entity type {type_name}"))
            .0;
        SpawnerData {
            type_id,
            min_count,
            max_count,
            weight,
        }
    }
    // `WeightedList.builder().add(data, weight)` in declaration order.
    vec![
        entry("minecraft:blaze", 2, 3, 10),
        entry("minecraft:zombified_piglin", 4, 4, 5),
        entry("minecraft:wither_skeleton", 5, 5, 8),
        entry("minecraft:skeleton", 5, 5, 2),
        entry("minecraft:magma_cube", 4, 4, 3),
    ]
    .into_boxed_slice()
});

/// `NetherFortressStructure.FORTRESS_ENEMIES` as a `WeightedList`'s entries
/// (`WeightedList` keeps the order its cumulative-weight scan needs).
pub fn fortress_enemies() -> &'static [SpawnerData] {
    &FORTRESS_ENEMIES
}

impl NetherFortressStructure {
    /// `NetherFortressStructure.CODEC` is `simpleCodec` with no extra fields.
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for NetherFortressStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:fortress"
    }

    /// `NetherFortressStructure.findGenerationPoint` and `generatePieces`
    /// (`NetherFortressStructure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        _rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let chunk_pos = ctx.chunk_pos;
        // `new BlockPos(chunkPos.getMinBlockX(), 64, chunkPos.getMinBlockZ())`.
        let start_pos = BlockPos::new(chunk_pos.x << 4, MAGIC_START_Y, chunk_pos.z << 4);
        
        Some(GenerationStub::deferred(start_pos, move |builder| {
            // `new NetherFortressPieces.StartPiece(random, chunkPos.getBlockX(2),
            // chunkPos.getBlockZ(2))` (`NetherFortressStructure`).
            let west = (chunk_pos.x << 4) + 2;
            let north = (chunk_pos.z << 4) + 2;
            let direction = random_horizontal_direction(random);
            let start = StartPiece::new(direction, west, north);
            
            let mut gen_ctx = FortressGen::new();
            gen_ctx.start_bb = *start.get_bounding_box();
            let start_index = gen_ctx.add_piece(Box::new(start));
            gen_ctx.expand(start_index, random);
            while let Some(index) = gen_ctx.next_pending(random) {
                gen_ctx.expand(index, random);
            }
            
            builder.pieces = gen_ctx
                .pieces
                .into_iter()
                .map(|slot| {
                    slot.expect("every piece is put back after expanding")
                        .into_structure_piece()
                })
                .collect();
            // `builder.moveInsideHeights(context.random(), 48, 70)`.
            builder.move_inside_heights(random, 48, 70);
        }))
    }
}
