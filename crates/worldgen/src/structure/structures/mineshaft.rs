//! `MineshaftStructure`
//! (115 lines) and `MineshaftPieces` (1386 lines): the abandoned
//! mineshaft (normal and mesa), the corridor / crossing / room / stairs
//! pieces, the spider spawner, the chest-minecart loot and the
//! pillar-or-chain support columns.
//!
//! Vanilla's `StructurePiece.addChildren` calls back into
//! `MineshaftPieces.generateAndAddPiece`, which needs the generation-wide
//! piece list — not reachable from the frozen `StructurePiece::add_children`
//! signature (`&mut dyn StructurePieceAccessor`, no way back to the concrete
//! list). The port therefore keeps a module-private `ShaftPiece` trait whose
//! `gen_children` takes that list and a `ShaftGen`; the public trait's
//! `add_children` stays the vanilla no-op, exactly like a piece that never
//! generates children. Vanilla also threads the start piece through every call
//! for two reads — `startPiece.type` and its bounding-box corner
//! (`MineshaftPieces`) — which `ShaftGen` carries instead.
//!
//! `MineShaftCorridor.fillColumnDown` (`MineshaftPieces`) is an
//! override with no call site anywhere in vanilla (the mineshaft pieces never
//! call `fillColumnDown`), so it is not ported.

use std::cell::{Cell, RefCell};

use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::feature::Axis;
use crate::random_state::RandomState;
use crate::structure::piece::{
    create_bounding_box, is_replaceable_by_structures, piece_get_block, piece_is_interior,
    piece_world_pos, place_block_impl, set_spawner_entity_id, Direction, PieceState, StructurePiece,
    StructurePieceAccessor,
};
use crate::structure::{
    BoundingBox, ChunkGeneratorAccess, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel, StructurePiecesBuilder,
};

/// `BuiltInLootTables.ABANDONED_MINESHAFT`.
const ABANDONED_MINESHAFT: &str = "minecraft:chests/abandoned_mineshaft";

/// `MineshaftPieces.MAX_DEPTH` (`MineshaftPieces`).
const MAX_DEPTH: i32 = 8;
/// The horizontal limit `MineshaftPieces.generateAndAddPiece` enforces
/// (`MineshaftPieces`).
const MAX_DISTANCE: i32 = 80;

/// `MineshaftStructure.Type` (`MineshaftStructure`): the wood,
/// planks and fence the shaft is built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MineshaftType {
    Normal,
    Mesa,
}

impl MineshaftType {
    /// `MineshaftStructure.Type.CODEC` (`MineshaftStructure`).
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "normal" => Self::Normal,
            "mesa" => Self::Mesa,
            _ => return None,
        })
    }

    /// `Type.getWoodState` (`MineshaftStructure`).
    fn wood(self) -> BlockState {
        match self {
            Self::Normal => block("minecraft:oak_log").default_state(),
            Self::Mesa => block("minecraft:dark_oak_log").default_state(),
        }
    }

    /// `Type.getPlanksState` (`MineshaftStructure`).
    fn planks(self) -> BlockState {
        match self {
            Self::Normal => block("minecraft:oak_planks").default_state(),
            Self::Mesa => block("minecraft:dark_oak_planks").default_state(),
        }
    }

    /// `Type.getFenceState` (`MineshaftStructure`).
    fn fence(self) -> BlockState {
        match self {
            Self::Normal => block("minecraft:oak_fence").default_state(),
            Self::Mesa => block("minecraft:dark_oak_fence").default_state(),
        }
    }
}

/// `StructurePiece.CAVE_AIR`.
fn cave_air() -> BlockState {
    block("minecraft:cave_air").default_state()
}

// ---------------------------------------------------------------------------
// The piece list
// ---------------------------------------------------------------------------

/// Vanilla keeps every generated piece in one list: `findCollisionPiece`
/// scans it and the piece being expanded is itself still in it. Rust cannot
/// hold `&mut Vec` and `&dyn` into the same vector, so a slot keeps the
/// piece's bounding box (the only thing the collision scan reads) while the
/// piece object is lifted out for the duration of its own expansion.
/// `boxes` mirrors vanilla's list order for `findCollisionPiece`.
#[derive(Default)]
struct PieceList {
    slots: Vec<Slot>,
    boxes: Vec<BoundingBox>,
}

struct Slot {
    bb: BoundingBox,
    piece: Option<Box<dyn StructurePiece>>,
}

impl PieceList {
    fn new() -> Self {
        Self::default()
    }

    /// `StructurePiecesBuilder.addPiece` (`StructurePiecesBuilder`).
    fn add_piece(&mut self, piece: Box<dyn StructurePiece>) {
        let bb = *piece.get_bounding_box();
        self.slots.push(Slot { bb, piece: Some(piece) });
        self.boxes.push(bb);
    }

    fn push_pending(&mut self, bb: BoundingBox) -> usize {
        self.slots.push(Slot { bb, piece: None });
        self.boxes.push(bb);
        self.slots.len() - 1
    }

    fn fill(&mut self, idx: usize, piece: Box<dyn StructurePiece>) {
        debug_assert_eq!(*piece.get_bounding_box(), self.slots[idx].bb);
        self.slots[idx].piece = Some(piece);
    }

    /// `accessor.addPiece(piece)` followed by the immediate recursion
    /// `piece.addChildren(startPiece, accessor, random)`
    /// (`MineshaftPieces`): the new piece is visible to
    /// `findCollisionPiece` while it expands its own children.
    fn add_and_expand(
        &mut self,
        piece: Box<dyn ShaftPiece>,
        gen_ctx: &ShaftGen,
        random: &mut WorldgenRandom,
    ) {
        let idx = self.push_pending(*piece.get_bounding_box());
        piece.gen_children(gen_ctx, self, random);
        self.fill(idx, piece.into_structure_piece());
    }

    /// `StructurePiecesBuilder.getBoundingBox` (`StructurePiecesBuilder`).
    fn bounding_box(&self) -> BoundingBox {
        create_bounding_box(self.boxes.iter())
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

    fn into_pieces(self) -> Vec<Box<dyn StructurePiece>> {
        self.slots
            .into_iter()
            .map(|s| s.piece.expect("every slot is filled after generation"))
            .collect()
    }
}

impl StructurePieceAccessor for PieceList {
    fn add_piece(&mut self, piece: Box<dyn StructurePiece>) {
        PieceList::add_piece(self, piece);
    }

    fn find_collision_piece(&self, box_: &BoundingBox) -> Option<usize> {
        self.boxes.iter().position(|bb| bb.intersects(box_))
    }
}

// ---------------------------------------------------------------------------
// Piece generation
// ---------------------------------------------------------------------------

/// `RandomSource.nextBoolean()` (`BitRandomSource`) for the
/// generation `WorldgenRandom`, which does not expose the legacy
/// `nextBoolean` convenience (`WorldgenRandom extends BitRandomSource` in
/// vanilla, so the same `next(1) != 0` draw).
fn next_boolean(random: &mut WorldgenRandom) -> bool {
    random.next(1) != 0
}

/// The generation-wide state `generateAndAddPiece` reads off the start piece
/// (`MineshaftPieces`).
struct ShaftGen {
    ty: MineshaftType,
    start_min_x: i32,
    start_min_z: i32,
}

/// One mineshaft piece that can generate children. `gen_children` is the
/// vanilla `addChildren` body; see the module docs for why it takes the list
/// and start piece directly.
trait ShaftPiece: StructurePiece {
    fn gen_children(&self, gen_ctx: &ShaftGen, list: &mut PieceList, random: &mut WorldgenRandom);

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece>;
}

/// `MineshaftPieces.createRandomShaftPiece` (`MineshaftPieces`).
fn create_random_shaft_piece(
    gen_ctx: &ShaftGen,
    accessor: &dyn StructurePieceAccessor,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<Box<dyn ShaftPiece>> {
    let random_selection = random.next_int_bound(100);
    if random_selection >= 80 {
        let crossing_box =
            MineShaftCrossing::find_crossing(accessor, random, foot_x, foot_y, foot_z, direction);
        if let Some(box_) = crossing_box {
            return Some(Box::new(MineShaftCrossing::new(depth, box_, direction, gen_ctx.ty)));
        }
    } else if random_selection >= 70 {
        let stairs_box = MineShaftStairs::find_stairs(accessor, foot_x, foot_y, foot_z, direction);
        if let Some(box_) = stairs_box {
            return Some(Box::new(MineShaftStairs::new(depth, box_, direction, gen_ctx.ty)));
        }
    } else {
        let corridor_box =
            MineShaftCorridor::find_corridor_size(accessor, random, foot_x, foot_y, foot_z, direction);
        if let Some(box_) = corridor_box {
            return Some(Box::new(MineShaftCorridor::new(
                depth, random, box_, direction, gen_ctx.ty,
            )));
        }
    }
    None
}

/// `MineshaftPieces.generateAndAddPiece` (`MineshaftPieces`):
/// returns the new piece's bounding box (the only thing the callers read off
/// the returned piece).
#[allow(clippy::too_many_arguments)]
fn generate_and_add_piece(
    gen_ctx: &ShaftGen,
    list: &mut PieceList,
    random: &mut WorldgenRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: Direction,
    depth: i32,
) -> Option<BoundingBox> {
    if depth > MAX_DEPTH {
        return None;
    }
    if (foot_x - gen_ctx.start_min_x).abs() > MAX_DISTANCE
        || (foot_z - gen_ctx.start_min_z).abs() > MAX_DISTANCE
    {
        return None;
    }
    let new_piece = create_random_shaft_piece(
        gen_ctx,
        list,
        random,
        foot_x,
        foot_y,
        foot_z,
        direction,
        depth + 1,
    )?;
    let bb = *new_piece.get_bounding_box();
    list.add_and_expand(new_piece, gen_ctx, random);
    Some(bb)
}

// ---------------------------------------------------------------------------
// Placement helpers honouring `MineShaftPiece.canBeReplaced`
// ---------------------------------------------------------------------------

/// `MineShaftPiece.canBeReplaced` (`MineshaftPieces`): the shaft
/// never replaces its own timber or an iron chain.
fn can_be_replaced(
    ty: MineshaftType,
    state: &PieceState,
    level: &dyn StructureLevel,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) -> bool {
    let existing = piece_get_block(state, level, x, y, z, chunk_bb);
    existing.block() != ty.planks().block()
        && existing.block() != ty.wood().block()
        && existing.block() != ty.fence().block()
        && existing.block() != block("minecraft:iron_chain")
}

/// `StructurePiece.placeBlock` for a mineshaft piece (`StructurePiece`).
#[allow(clippy::too_many_arguments)]
fn place(
    ty: MineshaftType,
    state: &PieceState,
    level: &mut dyn StructureLevel,
    block_state: BlockState,
    x: i32,
    y: i32,
    z: i32,
    chunk_bb: &BoundingBox,
) {
    place_block_impl(state, level, block_state, x, y, z, chunk_bb, |lvl, x, y, z| {
        can_be_replaced(ty, state, lvl, x, y, z, chunk_bb)
    });
}

/// `StructurePiece.generateBox(..., edge, fill, skipAir)`
/// (`StructurePiece`) for a mineshaft piece.
#[allow(clippy::too_many_arguments)]
fn gen_box(
    ty: MineshaftType,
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
                    place(ty, state, level, fill_block, x, y, z, chunk_bb);
                } else {
                    place(ty, state, level, edge_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.generateMaybeBox` (`StructurePiece`) for a
/// mineshaft piece.
#[allow(clippy::too_many_arguments)]
fn gen_maybe_box(
    ty: MineshaftType,
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    random: &mut WorldgenRandom,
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
                    place(ty, state, level, fill_block, x, y, z, chunk_bb);
                } else {
                    place(ty, state, level, edge_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.generateUpperHalfSphere` (`StructurePiece`)
/// for a mineshaft piece.
#[allow(clippy::too_many_arguments)]
fn gen_upper_half_sphere(
    ty: MineshaftType,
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
                    place(ty, state, level, fill_block, x, y, z, chunk_bb);
                }
            }
        }
    }
}

/// `StructurePiece.isSupportingBox` (`MineshaftPieces`).
fn is_supporting_box(
    state: &PieceState,
    level: &dyn StructureLevel,
    chunk_bb: &BoundingBox,
    x0: i32,
    x1: i32,
    y1: i32,
    z0: i32,
) -> bool {
    for x in x0..=x1 {
        if piece_get_block(state, level, x, y1 + 1, z0, chunk_bb).is_air() {
            return false;
        }
    }
    true
}

/// `MineshaftPieces.fillColumnBetween` (`MineshaftPieces`).
fn fill_column_between(
    level: &mut dyn StructureLevel,
    pillar_state: BlockState,
    x: i32,
    z: i32,
    bottom_inclusive: i32,
    top_exclusive: i32,
) {
    for pillar_y in bottom_inclusive..top_exclusive {
        level.set_block_state(BlockPos::new(x, pillar_y, z), pillar_state);
    }
}

/// `MineShaftCorridor.canPlaceColumnOnTopOf` (`MineshaftPieces`):
/// `stateBelow.isFaceSturdy(level, posBelow, Direction.UP, SupportType.FULL)`.
fn can_place_column_on_top_of(state_below: BlockState) -> bool {
    state_below.is_face_sturdy(Direction::Up.get_3d_data_value() as u8)
}

/// `MineShaftCorridor.canHangChainBelow` (`MineshaftPieces`):
/// `Block.canSupportCenter(level, posAbove, DOWN) && !(getBlock() instanceof
/// FallingBlock)`. `canSupportCenter` (`Block`) is
/// `!(UNSTABLE_BOTTOM_CENTER && DOWN) && isFaceSturdy(.., SupportType.CENTER)`;
/// the CENTER face bit is the extracted `sturdy_center` column (a fence's post
/// covers the center column, so a fence above hangs a chain: FULL is wrong here).
fn can_hang_chain_below(state_above: BlockState) -> bool {
    !state_above.is_in_tag("minecraft:unstable_bottom_center")
        && state_above.is_face_center_sturdy(Direction::Down.get_3d_data_value() as u8)
        && !is_falling_block(state_above)
}

/// The `FallingBlock` hierarchy (`Block`'s `instanceof FallingBlock`):
/// anvils, sand / red sand / gravel, the concrete powders and the dragon egg.
fn is_falling_block(state: BlockState) -> bool {
    const FALLING: &[&str] = &[
        "minecraft:anvil",
        "minecraft:chipped_anvil",
        "minecraft:damaged_anvil",
        "minecraft:sand",
        "minecraft:red_sand",
        "minecraft:gravel",
        "minecraft:dragon_egg",
        "minecraft:white_concrete_powder",
        "minecraft:orange_concrete_powder",
        "minecraft:magenta_concrete_powder",
        "minecraft:light_blue_concrete_powder",
        "minecraft:yellow_concrete_powder",
        "minecraft:lime_concrete_powder",
        "minecraft:pink_concrete_powder",
        "minecraft:gray_concrete_powder",
        "minecraft:light_gray_concrete_powder",
        "minecraft:cyan_concrete_powder",
        "minecraft:purple_concrete_powder",
        "minecraft:blue_concrete_powder",
        "minecraft:brown_concrete_powder",
        "minecraft:green_concrete_powder",
        "minecraft:red_concrete_powder",
        "minecraft:black_concrete_powder",
    ];
    FALLING.contains(&state.block().name())
}

/// `BiomeTags.MINESHAFT_BLOCKING` (`BiomeTags`): the deep dark, where no
/// shaft may generate.
const MINESHAFT_BLOCKING: &str = "minecraft:mineshaft_blocking";

/// `MineShaftPiece.isInInvalidLocation` (`MineshaftPieces`),
/// shared by every shaft piece: the biome test at the box centre, then the
/// liquid scan over the box grown by one block and clipped to the chunk.
fn is_in_invalid_location(
     state: &PieceState,
     level: &dyn StructureLevel,
     chunk_bb: &BoundingBox,
 ) -> bool {
     let bb = state.bounding_box;
     let x0 = (bb.min_x - 1).max(chunk_bb.min_x);
     let y0 = (bb.min_y - 1).max(chunk_bb.min_y);
     let z0 = (bb.min_z - 1).max(chunk_bb.min_z);
     let x1 = (bb.max_x + 1).min(chunk_bb.max_x);
     let y1 = (bb.max_y + 1).min(chunk_bb.max_y);
     let z1 = (bb.max_z + 1).min(chunk_bb.max_z);
    // `new BlockPos.MutableBlockPos((x0 + x1) / 2, (y0 + y1) / 2, (z0 + z1) / 2)`
    // (`MineshaftPieces`), Java's truncating division.
    let centre = BlockPos::new((x0 + x1) / 2, (y0 + y1) / 2, (z0 + z1) / 2);
    if level.biome_is_in_tag(centre, MINESHAFT_BLOCKING) {
        return true;
    }
    for x in x0..=x1 {
        for z in z0..=z1 {
            if level.block_state(BlockPos::new(x, y0, z)).physics().liquid
                || level.block_state(BlockPos::new(x, y1, z)).physics().liquid
            {
                return true;
            }
        }
    }
    for x in x0..=x1 {
        for y in y0..=y1 {
            if level.block_state(BlockPos::new(x, y, z0)).physics().liquid
                || level.block_state(BlockPos::new(x, y, z1)).physics().liquid
            {
                return true;
            }
        }
    }
    for z in z0..=z1 {
        for y in y0..=y1 {
            if level.block_state(BlockPos::new(x0, y, z)).physics().liquid
                || level.block_state(BlockPos::new(x1, y, z)).physics().liquid
            {
                return true;
            }
        }
    }
    false
}

/// `MineShaftPiece.setPlanksBlock` (`MineshaftPieces`).
fn set_planks_block(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    planks_block: BlockState,
    x: i32,
    y: i32,
    z: i32,
) {
    if piece_is_interior(state, level, x, y, z, chunk_bb) {
        let pos = piece_world_pos(state, x, y, z);
        let existing = level.block_state(pos);
        if !existing.is_face_sturdy(Direction::Up.get_3d_data_value() as u8) {
            level.set_block_state(pos, planks_block);
        }
    }
}

// ---------------------------------------------------------------------------
// MineShaftCorridor
// ---------------------------------------------------------------------------

/// `MineshaftPieces.MineShaftCorridor` (`MineshaftPieces`).
pub struct MineShaftCorridor {
    state: PieceState,
    ty: MineshaftType,
    /// `hasRails` (`MineshaftPieces`).
    has_rails: bool,
    /// `spiderCorridor` (`MineshaftPieces`).
    spider_corridor: bool,
    /// `hasPlacedSpider` (`MineshaftPieces`).
    has_placed_spider: Cell<bool>,
    /// `numSections` (`MineshaftPieces`).
    num_sections: i32,
}

impl MineShaftCorridor {
    /// `MineShaftCorridor(int, RandomSource, BoundingBox, Direction, Type)`
    /// (`MineshaftPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        bounding_box: BoundingBox,
        direction: Direction,
        ty: MineshaftType,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        let has_rails = random.next_int_bound(3) == 0;
        // Java short-circuits: `nextInt(23)` is not drawn when rails are present.
        let spider_corridor = !has_rails && random.next_int_bound(23) == 0;
        let num_sections = if direction.axis() == Axis::Z {
            bounding_box.z_span() / 5
        } else {
            bounding_box.x_span() / 5
        };
        Self {
            state,
            ty,
            has_rails,
            spider_corridor,
            has_placed_spider: Cell::new(false),
            num_sections,
        }
    }

    /// `MineShaftCorridor.findCorridorSize` (`MineshaftPieces`).
    fn find_corridor_size(
        accessor: &dyn StructurePieceAccessor,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
    ) -> Option<BoundingBox> {
        let mut corridor_length = random.next_int_bound(3) + 2;
        while corridor_length > 0 {
            let block_length = corridor_length * 5;
            let mut box_ = match direction {
                Direction::North => BoundingBox::new(0, 0, -(block_length - 1), 2, 2, 0),
                Direction::South => BoundingBox::new(0, 0, 0, 2, 2, block_length - 1),
                Direction::West => BoundingBox::new(-(block_length - 1), 0, 0, 0, 2, 2),
                Direction::East => BoundingBox::new(0, 0, 0, block_length - 1, 2, 2),
                // `Direction.Plane.VERTICAL` never reaches this switch.
                _ => BoundingBox::new(0, 0, -(block_length - 1), 2, 2, 0),
            };
            box_.move_by(foot_x, foot_y, foot_z);
            if accessor.find_collision_piece(&box_).is_none() {
                return Some(box_);
            }
            corridor_length -= 1;
        }
        None
    }

    /// `MineShaftCorridor.createChest` (`MineshaftPieces`): the
    /// chest is a minecart on a rail, so `StructurePiece.createChest`'s block
    /// path does not apply.
    #[allow(clippy::too_many_arguments)]
    fn create_chest(
        &self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut WorldgenRandom,
        x: i32,
        y: i32,
        z: i32,
    ) -> bool {
        let pos = piece_world_pos(&self.state, x, y, z);
        if chunk_bb.is_inside_pos(pos)
            && piece_get_block(&self.state, level, x, y, z, chunk_bb).is_air()
            && !piece_get_block(&self.state, level, x, y - 1, z, chunk_bb).is_air()
        {
            let rail = block("minecraft:rail").default_state();
            let shape = if random.next_boolean() {
                "north_south"
            } else {
                "east_west"
            };
            let state = rail.with_property("shape", shape).unwrap_or(rail);
            place(self.ty, &self.state, level, state, x, y, z, chunk_bb);
            // `MinecartChest.setInitialPos` + `setLootTable`
            // (`AbstractMinecartContainer`): position and loot seed.
            let mut nbt = mc_nbt::Compound::new();
            nbt.insert(
                "LootTable",
                mc_nbt::Tag::String(ABANDONED_MINESHAFT.to_string()),
            );
            nbt.insert("LootTableSeed", mc_nbt::Tag::Long(random.next_long()));
            level.add_fresh_entity(
                "minecraft:chest_minecart",
                pos.x as f64 + 0.5,
                pos.y as f64 + 0.5,
                pos.z as f64 + 0.5,
                Some(&nbt),
            );
            true
        } else {
            false
        }
    }

    /// `MineShaftCorridor.placeDoubleLowerOrUpperSupport`
    /// (`MineshaftPieces`).
    fn place_double_lower_or_upper_support(
        &self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x: i32,
        y: i32,
        z: i32,
    ) {
        let wood = self.ty.wood();
        let planks = self.ty.planks();
        if piece_get_block(&self.state, level, x, y, z, chunk_bb).block() == planks.block() {
            self.fill_pillar_down_or_chain_up(level, wood, x, y, z, chunk_bb);
        }
        if piece_get_block(&self.state, level, x + 2, y, z, chunk_bb).block() == planks.block() {
            self.fill_pillar_down_or_chain_up(level, wood, x + 2, y, z, chunk_bb);
        }
    }

    /// `MineShaftCorridor.fillPillarDownOrChainUp`
    /// (`MineshaftPieces`).
    fn fill_pillar_down_or_chain_up(
        &self,
        level: &mut dyn StructureLevel,
        pillar_state: BlockState,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) {
        let start = piece_world_pos(&self.state, x, y, z);
        if !chunk_bb.is_inside_pos(start) {
            return;
        }
        let world_y = start.y;
        let max_y = level.min_y() + level.height_span() - 1;
        let mut distance = 1;
        let mut check_below = true;
        let mut check_above = true;
        while check_below || check_above {
            if check_below {
                let below_y = world_y - distance;
                let below_state = level.block_state(BlockPos::new(start.x, below_y, start.z));
                let empty_below = is_replaceable_by_structures(below_state)
                    && below_state.block() != block("minecraft:lava");
                if !empty_below && can_place_column_on_top_of(below_state) {
                    fill_column_between(
                        level,
                        pillar_state,
                        start.x,
                        start.z,
                        world_y - distance + 1,
                        world_y,
                    );
                    return;
                }
                check_below = distance <= 20 && empty_below && below_y > level.min_y() + 1;
            }
            if check_above {
                let above_y = world_y + distance;
                let above_state = level.block_state(BlockPos::new(start.x, above_y, start.z));
                let empty_above = is_replaceable_by_structures(above_state);
                if !empty_above && can_hang_chain_below(above_state) {
                    level.set_block_state(BlockPos::new(start.x, world_y + 1, start.z), self.ty.fence());
                    fill_column_between(
                        level,
                        block("minecraft:iron_chain").default_state(),
                        start.x,
                        start.z,
                        world_y + 2,
                        world_y + distance,
                    );
                    return;
                }
                check_above = distance <= 50 && empty_above && above_y < max_y;
            }
            distance += 1;
        }
    }

    /// `MineShaftCorridor.placeSupport` (`MineshaftPieces`).
    #[allow(clippy::too_many_arguments)]
    fn place_support(
        &self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x0: i32,
        y0: i32,
        z: i32,
        y1: i32,
        x1: i32,
        random: &mut WorldgenRandom,
    ) {
        if is_supporting_box(&self.state, level, chunk_bb, x0, x1, y1, z) {
            let planks = self.ty.planks();
            let fence = self.ty.fence();
            let west_fence = fence.with_property("west", "true").unwrap_or(fence);
            let east_fence = fence.with_property("east", "true").unwrap_or(fence);
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                x0,
                y0,
                z,
                x0,
                y1 - 1,
                z,
                west_fence,
                cave_air(),
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                x1,
                y0,
                z,
                x1,
                y1 - 1,
                z,
                east_fence,
                cave_air(),
                false,
            );
            if random.next_int_bound(4) == 0 {
                gen_box(
                    self.ty,
                    &self.state,
                    level,
                    chunk_bb,
                    x0,
                    y1,
                    z,
                    x0,
                    y1,
                    z,
                    planks,
                    cave_air(),
                    false,
                );
                gen_box(
                    self.ty,
                    &self.state,
                    level,
                    chunk_bb,
                    x1,
                    y1,
                    z,
                    x1,
                    y1,
                    z,
                    planks,
                    cave_air(),
                    false,
                );
            } else {
                gen_box(
                    self.ty,
                    &self.state,
                    level,
                    chunk_bb,
                    x0,
                    y1,
                    z,
                    x1,
                    y1,
                    z,
                    planks,
                    cave_air(),
                    false,
                );
                let torch = block("minecraft:wall_torch").default_state();
                let south_torch = torch.with_property("facing", "south").unwrap_or(torch);
                let north_torch = torch.with_property("facing", "north").unwrap_or(torch);
                crate::structure::piece::maybe_generate_block(
                    &self.state,
                    level,
                    chunk_bb,
                    random,
                    0.05,
                    x0 + 1,
                    y1,
                    z - 1,
                    south_torch,
                );
                crate::structure::piece::maybe_generate_block(
                    &self.state,
                    level,
                    chunk_bb,
                    random,
                    0.05,
                    x0 + 1,
                    y1,
                    z + 1,
                    north_torch,
                );
            }
        }
    }

    /// `MineShaftCorridor.maybePlaceCobWeb` (`MineshaftPieces`).
    /// The `&&` order matters: a non-interior cell draws no random number.
    #[allow(clippy::too_many_arguments)]
    fn maybe_place_cob_web(
        &self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        random: &mut WorldgenRandom,
        probability: f32,
        x: i32,
        y: i32,
        z: i32,
    ) {
        if piece_is_interior(&self.state, level, x, y, z, chunk_bb)
            && random.next_float() < probability
            && self.has_sturdy_neighbours(level, chunk_bb, x, y, z, 2)
        {
            place(
                self.ty,
                &self.state,
                level,
                block("minecraft:cobweb").default_state(),
                x,
                y,
                z,
                chunk_bb,
            );
        }
    }

    /// `MineShaftCorridor.hasSturdyNeighbours` (`MineshaftPieces`).
    fn has_sturdy_neighbours(
        &self,
        level: &dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x: i32,
        y: i32,
        z: i32,
        count: i32,
    ) -> bool {
        let world_pos = piece_world_pos(&self.state, x, y, z);
        let mut sturdy_neighbours = 0;
        for direction in Direction::VALUES {
            let (dx, dy, dz) = direction.step();
            let neighbour = BlockPos::new(world_pos.x + dx, world_pos.y + dy, world_pos.z + dz);
            if chunk_bb.is_inside_pos(neighbour)
                && level
                    .block_state(neighbour)
                    .is_face_sturdy(direction.opposite().get_3d_data_value() as u8)
            {
                sturdy_neighbours += 1;
                if sturdy_neighbours >= count {
                    return true;
                }
            }
        }
        false
    }
}

impl StructurePiece for MineShaftCorridor {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.MINE_SHAFT_CORRIDOR` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "MSCorridor"
    }

    fn can_be_replaced(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> bool {
        can_be_replaced(self.ty, &self.state, level, x, y, z, chunk_bb)
    }

    /// `MineShaftCorridor.postProcess` (`MineshaftPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        if is_in_invalid_location(&self.state, level, chunk_bb) {
            return;
        }
        let length = self.num_sections * 5 - 1;
        let planks = self.ty.planks();
        gen_box(
            self.ty,
            &self.state,
            level,
            chunk_bb,
            0,
            0,
            0,
            2,
            1,
            length,
            cave_air(),
            cave_air(),
            false,
        );
        gen_maybe_box(
            self.ty,
            &self.state,
            level,
            chunk_bb,
            random,
            0.8,
            0,
            2,
            0,
            2,
            2,
            length,
            cave_air(),
            cave_air(),
            false,
            false,
        );
        if self.spider_corridor {
            gen_maybe_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                random,
                0.6,
                0,
                0,
                0,
                2,
                1,
                length,
                block("minecraft:cobweb").default_state(),
                cave_air(),
                false,
                true,
            );
        }
        for section in 0..self.num_sections {
            let z = 2 + section * 5;
            self.place_support(level, chunk_bb, 0, 0, z, 2, 2, random);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.1, 0, 2, z - 1);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.1, 2, 2, z - 1);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.1, 0, 2, z + 1);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.1, 2, 2, z + 1);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.05, 0, 2, z - 2);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.05, 2, 2, z - 2);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.05, 0, 2, z + 2);
            self.maybe_place_cob_web(level, chunk_bb, random, 0.05, 2, 2, z + 2);
            if random.next_int_bound(100) == 0 {
                self.create_chest(level, chunk_bb, random, 2, 0, z - 1);
            }
            if random.next_int_bound(100) == 0 {
                self.create_chest(level, chunk_bb, random, 0, 0, z + 1);
            }
            if self.spider_corridor && !self.has_placed_spider.get() {
                let new_z = z - 1 + random.next_int_bound(3);
                let pos = piece_world_pos(&self.state, 1, 0, new_z);
                if chunk_bb.is_inside_pos(pos)
                    && piece_is_interior(&self.state, level, 1, 0, new_z, chunk_bb)
                {
                    self.has_placed_spider.set(true);
                    level.set_block_state(pos, block("minecraft:spawner").default_state());
                    // `BaseSpawner.setEntityId(EntityType.CAVE_SPIDER, random)`
                    // (`MineshaftPieces`); the vanilla `random`
                    // argument only feeds the weighted-list draw, which is empty
                    // for a freshly placed spawner.
                    set_spawner_entity_id(level, pos, "minecraft:cave_spider");
                }
            }
        }
        for x in 0..=2 {
            for z in 0..=length {
                set_planks_block(&self.state, level, chunk_bb, planks, x, -1, z);
            }
        }
        self.place_double_lower_or_upper_support(level, chunk_bb, 0, -1, 2);
        if self.num_sections > 1 {
            self.place_double_lower_or_upper_support(level, chunk_bb, 0, -1, length - 2);
        }
        if self.has_rails {
            let rail = block("minecraft:rail").default_state();
            let north_south = rail.with_property("shape", "north_south").unwrap_or(rail);
            for z in 0..=length {
                let floor = piece_get_block(&self.state, level, 1, -1, z, chunk_bb);
                crate::feature::trace::structure_piece(|| {
                    format!("RF z={z} floor={} solid={}", crate::feature::trace::state_name(floor), floor.physics().solid_render as u8)
                });
                if !floor.is_air() && floor.physics().solid_render {
                    let probability = if piece_is_interior(&self.state, level, 1, 0, z, chunk_bb) {
                        0.7
                    } else {
                        0.9
                    };
                    crate::structure::piece::maybe_generate_block(
                        &self.state,
                        level,
                        chunk_bb,
                        random,
                        probability,
                        1,
                        0,
                        z,
                        north_south,
                    );
                }
            }
        }
    }
}

impl ShaftPiece for MineShaftCorridor {
    /// `MineShaftCorridor.addChildren` (`MineshaftPieces`).
    fn gen_children(&self, gen_ctx: &ShaftGen, list: &mut PieceList, random: &mut WorldgenRandom) {
        let bb = self.state.bounding_box;
        let depth = self.state.gen_depth;
        let end_selection = random.next_int_bound(4);
        if let Some(orientation) = self.state.orientation {
            match orientation {
                Direction::North => {
                    if end_selection <= 1 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x,
                            foot_y,
                            bb.min_z - 1,
                            orientation,
                            depth,
                        );
                    } else if end_selection == 2 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x - 1,
                            foot_y,
                            bb.min_z,
                            Direction::West,
                            depth,
                        );
                    } else {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x + 1,
                            foot_y,
                            bb.min_z,
                            Direction::East,
                            depth,
                        );
                    }
                }
                Direction::South => {
                    if end_selection <= 1 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x,
                            foot_y,
                            bb.max_z + 1,
                            orientation,
                            depth,
                        );
                    } else if end_selection == 2 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x - 1,
                            foot_y,
                            bb.max_z - 3,
                            Direction::West,
                            depth,
                        );
                    } else {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x + 1,
                            foot_y,
                            bb.max_z - 3,
                            Direction::East,
                            depth,
                        );
                    }
                }
                Direction::West => {
                    if end_selection <= 1 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x - 1,
                            foot_y,
                            bb.min_z,
                            orientation,
                            depth,
                        );
                    } else if end_selection == 2 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x,
                            foot_y,
                            bb.min_z - 1,
                            Direction::North,
                            depth,
                        );
                    } else {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x,
                            foot_y,
                            bb.max_z + 1,
                            Direction::South,
                            depth,
                        );
                    }
                }
                Direction::East => {
                    if end_selection <= 1 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x + 1,
                            foot_y,
                            bb.min_z,
                            orientation,
                            depth,
                        );
                    } else if end_selection == 2 {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x - 3,
                            foot_y,
                            bb.min_z - 1,
                            Direction::North,
                            depth,
                        );
                    } else {
                        let foot_y = bb.min_y - 1 + random.next_int_bound(3);
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x - 3,
                            foot_y,
                            bb.max_z + 1,
                            Direction::South,
                            depth,
                        );
                    }
                }
                // Vertical orientations never occur for a corridor.
                Direction::Up | Direction::Down => {}
            }
        }
        if depth < MAX_DEPTH {
            let horizontal = self.state.orientation;
            if horizontal != Some(Direction::North) && horizontal != Some(Direction::South) {
                let mut x = bb.min_x + 3;
                while x + 3 <= bb.max_x {
                    let selection = random.next_int_bound(5);
                    if selection == 0 {
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            x,
                            bb.min_y,
                            bb.min_z - 1,
                            Direction::North,
                            depth + 1,
                        );
                    } else if selection == 1 {
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            x,
                            bb.min_y,
                            bb.max_z + 1,
                            Direction::South,
                            depth + 1,
                        );
                    }
                    x += 5;
                }
            } else {
                let mut z = bb.min_z + 3;
                while z + 3 <= bb.max_z {
                    let selection = random.next_int_bound(5);
                    if selection == 0 {
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.min_x - 1,
                            bb.min_y,
                            z,
                            Direction::West,
                            depth + 1,
                        );
                    } else if selection == 1 {
                        generate_and_add_piece(
                            gen_ctx,
                            list,
                            random,
                            bb.max_x + 1,
                            bb.min_y,
                            z,
                            Direction::East,
                            depth + 1,
                        );
                    }
                    z += 5;
                }
            }
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// MineShaftCrossing
// ---------------------------------------------------------------------------

/// `MineshaftPieces.MineShaftCrossing` (`MineshaftPieces`).
pub struct MineShaftCrossing {
    state: PieceState,
    ty: MineshaftType,
    direction: Direction,
    is_two_floored: bool,
}

impl MineShaftCrossing {
    /// `MineShaftCrossing(int, BoundingBox, Direction, Type)`
    /// (`MineshaftPieces`): the orientation stays unset, so the
    /// piece places in absolute coordinates.
    pub fn new(
        gen_depth: i32,
        bounding_box: BoundingBox,
        direction: Direction,
        ty: MineshaftType,
    ) -> Self {
        Self {
            state: PieceState::new(gen_depth, bounding_box),
            ty,
            direction,
            is_two_floored: bounding_box.y_span() > 3,
        }
    }

    /// `MineShaftCrossing.findCrossing` (`MineshaftPieces`).
    fn find_crossing(
        accessor: &dyn StructurePieceAccessor,
        random: &mut WorldgenRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
    ) -> Option<BoundingBox> {
        let y1 = if random.next_int_bound(4) == 0 { 6 } else { 2 };
        let mut box_ = match direction {
            Direction::North => BoundingBox::new(-1, 0, -4, 3, y1, 0),
            Direction::South => BoundingBox::new(-1, 0, 0, 3, y1, 4),
            Direction::West => BoundingBox::new(-4, 0, -1, 0, y1, 3),
            Direction::East => BoundingBox::new(0, 0, -1, 4, y1, 3),
            _ => BoundingBox::new(-1, 0, -4, 3, y1, 0),
        };
        box_.move_by(foot_x, foot_y, foot_z);
        if accessor.find_collision_piece(&box_).is_some() {
            None
        } else {
            Some(box_)
        }
    }

    /// `MineShaftCrossing.placeSupportPillar` (`MineshaftPieces`).
    fn place_support_pillar(
        &self,
        level: &mut dyn StructureLevel,
        chunk_bb: &BoundingBox,
        x: i32,
        y0: i32,
        z: i32,
        y1: i32,
    ) {
        if !piece_get_block(&self.state, level, x, y1 + 1, z, chunk_bb).is_air() {
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                x,
                y0,
                z,
                x,
                y1,
                z,
                self.ty.planks(),
                cave_air(),
                false,
            );
        }
    }
}

impl StructurePiece for MineShaftCrossing {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.MINE_SHAFT_CROSSING` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "MSCrossing"
    }

    fn can_be_replaced(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> bool {
        can_be_replaced(self.ty, &self.state, level, x, y, z, chunk_bb)
    }

    /// `MineShaftCrossing.postProcess` (`MineshaftPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        if is_in_invalid_location(&self.state, level, chunk_bb) {
            return;
        }
        let bb = self.state.bounding_box;
        let air = cave_air();
        if self.is_two_floored {
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x + 1,
                bb.min_y,
                bb.min_z,
                bb.max_x - 1,
                bb.min_y + 2,
                bb.max_z,
                air,
                air,
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x,
                bb.min_y,
                bb.min_z + 1,
                bb.max_x,
                bb.min_y + 2,
                bb.max_z - 1,
                air,
                air,
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x + 1,
                bb.max_y - 2,
                bb.min_z,
                bb.max_x - 1,
                bb.max_y,
                bb.max_z,
                air,
                air,
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x,
                bb.max_y - 2,
                bb.min_z + 1,
                bb.max_x,
                bb.max_y,
                bb.max_z - 1,
                air,
                air,
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x + 1,
                bb.min_y + 3,
                bb.min_z + 1,
                bb.max_x - 1,
                bb.min_y + 3,
                bb.max_z - 1,
                air,
                air,
                false,
            );
        } else {
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x + 1,
                bb.min_y,
                bb.min_z,
                bb.max_x - 1,
                bb.max_y,
                bb.max_z,
                air,
                air,
                false,
            );
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                bb.min_x,
                bb.min_y,
                bb.min_z + 1,
                bb.max_x,
                bb.max_y,
                bb.max_z - 1,
                air,
                air,
                false,
            );
        }
        self.place_support_pillar(level, chunk_bb, bb.min_x + 1, bb.min_y, bb.min_z + 1, bb.max_y);
        self.place_support_pillar(level, chunk_bb, bb.min_x + 1, bb.min_y, bb.max_z - 1, bb.max_y);
        self.place_support_pillar(level, chunk_bb, bb.max_x - 1, bb.min_y, bb.min_z + 1, bb.max_y);
        self.place_support_pillar(level, chunk_bb, bb.max_x - 1, bb.min_y, bb.max_z - 1, bb.max_y);
        let planks = self.ty.planks();
        let y = bb.min_y - 1;
        for x in bb.min_x..=bb.max_x {
            for z in bb.min_z..=bb.max_z {
                set_planks_block(&self.state, level, chunk_bb, planks, x, y, z);
            }
        }
    }
}

impl ShaftPiece for MineShaftCrossing {
    /// `MineShaftCrossing.addChildren` (`MineshaftPieces`).
    fn gen_children(&self, gen_ctx: &ShaftGen, list: &mut PieceList, random: &mut WorldgenRandom) {
        let bb = self.state.bounding_box;
        let depth = self.state.gen_depth;
        match self.direction {
            Direction::North => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.min_z - 1, Direction::North, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x - 1, bb.min_y, bb.min_z + 1, Direction::West, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.max_x + 1, bb.min_y, bb.min_z + 1, Direction::East, depth,
                );
            }
            Direction::South => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.max_z + 1, Direction::South, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x - 1, bb.min_y, bb.min_z + 1, Direction::West, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.max_x + 1, bb.min_y, bb.min_z + 1, Direction::East, depth,
                );
            }
            Direction::West => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.min_z - 1, Direction::North, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.max_z + 1, Direction::South, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x - 1, bb.min_y, bb.min_z + 1, Direction::West, depth,
                );
            }
            Direction::East => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.min_z - 1, Direction::North, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x + 1, bb.min_y, bb.max_z + 1, Direction::South, depth,
                );
                generate_and_add_piece(
                    gen_ctx, list, random, bb.max_x + 1, bb.min_y, bb.min_z + 1, Direction::East, depth,
                );
            }
            Direction::Up | Direction::Down => {}
        }
        if self.is_two_floored {
            if next_boolean(random) {
                generate_and_add_piece(
                    gen_ctx,
                    list,
                    random,
                    bb.min_x + 1,
                    bb.min_y + 3 + 1,
                    bb.min_z - 1,
                    Direction::North,
                    depth,
                );
            }
            if next_boolean(random) {
                generate_and_add_piece(
                    gen_ctx,
                    list,
                    random,
                    bb.min_x - 1,
                    bb.min_y + 3 + 1,
                    bb.min_z + 1,
                    Direction::West,
                    depth,
                );
            }
            if next_boolean(random) {
                generate_and_add_piece(
                    gen_ctx,
                    list,
                    random,
                    bb.max_x + 1,
                    bb.min_y + 3 + 1,
                    bb.min_z + 1,
                    Direction::East,
                    depth,
                );
            }
            if next_boolean(random) {
                generate_and_add_piece(
                    gen_ctx,
                    list,
                    random,
                    bb.min_x + 1,
                    bb.min_y + 3 + 1,
                    bb.max_z + 1,
                    Direction::South,
                    depth,
                );
            }
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// MineShaftRoom
// ---------------------------------------------------------------------------

/// `MineshaftPieces.MineShaftRoom` (`MineshaftPieces`).
pub struct MineShaftRoom {
    state: PieceState,
    ty: MineshaftType,
    /// `childEntranceBoxes` (`MineshaftPieces`).
    child_entrance_boxes: RefCell<Vec<BoundingBox>>,
}

impl MineShaftRoom {
    /// `MineShaftRoom(int, RandomSource, int west, int north, Type)`
    /// (`MineshaftPieces`).
    pub fn new(
        gen_depth: i32,
        random: &mut WorldgenRandom,
        west: i32,
        north: i32,
        ty: MineshaftType,
    ) -> Self {
        let bounding_box = BoundingBox::new(
            west,
            50,
            north,
            west + 7 + random.next_int_bound(6),
            54 + random.next_int_bound(6),
            north + 7 + random.next_int_bound(6),
        );
        Self {
            state: PieceState::new(gen_depth, bounding_box),
            ty,
            child_entrance_boxes: RefCell::new(Vec::new()),
        }
    }
}

impl StructurePiece for MineShaftRoom {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.MINE_SHAFT_ROOM` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "MSRoom"
    }

    fn can_be_replaced(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> bool {
        can_be_replaced(self.ty, &self.state, level, x, y, z, chunk_bb)
    }

    /// `MineShaftRoom.move` (`MineshaftPieces`): the child
    /// entrance boxes move with the piece.
    fn move_piece(&mut self, dx: i32, dy: i32, dz: i32) {
        self.state.bounding_box.move_by(dx, dy, dz);
        for bb in self.child_entrance_boxes.borrow_mut().iter_mut() {
            bb.move_by(dx, dy, dz);
        }
    }

    /// `MineShaftRoom.postProcess` (`MineshaftPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        if is_in_invalid_location(&self.state, level, chunk_bb) {
            return;
        }
        let bb = self.state.bounding_box;
        gen_box(
            self.ty,
            &self.state,
            level,
            chunk_bb,
            bb.min_x,
            bb.min_y + 1,
            bb.min_z,
            bb.max_x,
            (bb.min_y + 3).min(bb.max_y),
            bb.max_z,
            cave_air(),
            cave_air(),
            false,
        );
        for entrance_box in self.child_entrance_boxes.borrow().iter() {
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                entrance_box.min_x,
                entrance_box.max_y - 2,
                entrance_box.min_z,
                entrance_box.max_x,
                entrance_box.max_y,
                entrance_box.max_z,
                cave_air(),
                cave_air(),
                false,
            );
        }
        gen_upper_half_sphere(
            self.ty,
            &self.state,
            level,
            chunk_bb,
            bb.min_x,
            bb.min_y + 4,
            bb.min_z,
            bb.max_x,
            bb.max_y,
            bb.max_z,
            cave_air(),
            false,
        );
    }
}

impl ShaftPiece for MineShaftRoom {
    /// `MineShaftRoom.addChildren` (`MineshaftPieces`).
    fn gen_children(&self, gen_ctx: &ShaftGen, list: &mut PieceList, random: &mut WorldgenRandom) {
        let bb = self.state.bounding_box;
        let depth = self.state.gen_depth;
        let mut height_space = bb.y_span() - 3 - 1;
        if height_space <= 0 {
            height_space = 1;
        }
        // North-facing entrances.
        let mut pos = 0;
        while pos < bb.x_span() {
            pos += random.next_int_bound(bb.x_span());
            if pos + 3 > bb.x_span() {
                break;
            }
            let foot_y = bb.min_y + random.next_int_bound(height_space) + 1;
            let child = generate_and_add_piece(
                gen_ctx,
                list,
                random,
                bb.min_x + pos,
                foot_y,
                bb.min_z - 1,
                Direction::North,
                depth,
            );
            if let Some(child_bb) = child {
                self.child_entrance_boxes.borrow_mut().push(BoundingBox::new(
                    child_bb.min_x,
                    child_bb.min_y,
                    bb.min_z,
                    child_bb.max_x,
                    child_bb.max_y,
                    bb.min_z + 1,
                ));
            }
            pos += 4;
        }
        // South-facing entrances.
        pos = 0;
        while pos < bb.x_span() {
            pos += random.next_int_bound(bb.x_span());
            if pos + 3 > bb.x_span() {
                break;
            }
            let foot_y = bb.min_y + random.next_int_bound(height_space) + 1;
            let child = generate_and_add_piece(
                gen_ctx,
                list,
                random,
                bb.min_x + pos,
                foot_y,
                bb.max_z + 1,
                Direction::South,
                depth,
            );
            if let Some(child_bb) = child {
                self.child_entrance_boxes.borrow_mut().push(BoundingBox::new(
                    child_bb.min_x,
                    child_bb.min_y,
                    bb.max_z - 1,
                    child_bb.max_x,
                    child_bb.max_y,
                    bb.max_z,
                ));
            }
            pos += 4;
        }
        // West-facing entrances.
        pos = 0;
        while pos < bb.z_span() {
            pos += random.next_int_bound(bb.z_span());
            if pos + 3 > bb.z_span() {
                break;
            }
            let foot_y = bb.min_y + random.next_int_bound(height_space) + 1;
            let child = generate_and_add_piece(
                gen_ctx,
                list,
                random,
                bb.min_x - 1,
                foot_y,
                bb.min_z + pos,
                Direction::West,
                depth,
            );
            if let Some(child_bb) = child {
                self.child_entrance_boxes.borrow_mut().push(BoundingBox::new(
                    bb.min_x,
                    child_bb.min_y,
                    child_bb.min_z,
                    bb.min_x + 1,
                    child_bb.max_y,
                    child_bb.max_z,
                ));
            }
            pos += 4;
        }
        // East-facing entrances.
        pos = 0;
        while pos < bb.z_span() {
            pos += random.next_int_bound(bb.z_span());
            if pos + 3 > bb.z_span() {
                break;
            }
            let foot_y = bb.min_y + random.next_int_bound(height_space) + 1;
            let child = generate_and_add_piece(
                gen_ctx,
                list,
                random,
                bb.max_x + 1,
                foot_y,
                bb.min_z + pos,
                Direction::East,
                depth,
            );
            if let Some(child_bb) = child {
                self.child_entrance_boxes.borrow_mut().push(BoundingBox::new(
                    bb.max_x - 1,
                    child_bb.min_y,
                    child_bb.min_z,
                    bb.max_x,
                    child_bb.max_y,
                    child_bb.max_z,
                ));
            }
            pos += 4;
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// MineShaftStairs
// ---------------------------------------------------------------------------

/// `MineshaftPieces.MineShaftStairs` (`MineshaftPieces`).
pub struct MineShaftStairs {
    state: PieceState,
    ty: MineshaftType,
}

impl MineShaftStairs {
    /// `MineShaftStairs(int, BoundingBox, Direction, Type)`
    /// (`MineshaftPieces`).
    pub fn new(
        gen_depth: i32,
        bounding_box: BoundingBox,
        direction: Direction,
        ty: MineshaftType,
    ) -> Self {
        let mut state = PieceState::new(gen_depth, bounding_box);
        state.set_orientation(Some(direction));
        Self { state, ty }
    }

    /// `MineShaftStairs.findStairs` (`MineshaftPieces`).
    fn find_stairs(
        accessor: &dyn StructurePieceAccessor,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: Direction,
    ) -> Option<BoundingBox> {
        let mut box_ = match direction {
            Direction::North => BoundingBox::new(0, -5, -8, 2, 2, 0),
            Direction::South => BoundingBox::new(0, -5, 0, 2, 2, 8),
            Direction::West => BoundingBox::new(-8, -5, 0, 0, 2, 2),
            Direction::East => BoundingBox::new(0, -5, 0, 8, 2, 2),
            _ => BoundingBox::new(0, -5, -8, 2, 2, 0),
        };
        box_.move_by(foot_x, foot_y, foot_z);
        if accessor.find_collision_piece(&box_).is_some() {
            None
        } else {
            Some(box_)
        }
    }
}

impl StructurePiece for MineShaftStairs {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.MINE_SHAFT_STAIRS` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "MSStairs"
    }

    fn can_be_replaced(
        &self,
        level: &dyn StructureLevel,
        x: i32,
        y: i32,
        z: i32,
        chunk_bb: &BoundingBox,
    ) -> bool {
        can_be_replaced(self.ty, &self.state, level, x, y, z, chunk_bb)
    }

    /// `MineShaftStairs.postProcess` (`MineshaftPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        // `if (!this.isInInvalidLocation(level, chunkBB))` (`MineshaftPieces`):
        // a rejected stair carves nothing, as the corridor and room gates do.
        if is_in_invalid_location(&self.state, level, chunk_bb) {
            return;
        }
        gen_box(
            self.ty, &self.state, level, chunk_bb, 0, 5, 0, 2, 7, 1, cave_air(), cave_air(), false,
        );
        gen_box(
            self.ty, &self.state, level, chunk_bb, 0, 0, 7, 2, 2, 8, cave_air(), cave_air(), false,
        );
        for i in 0..5 {
            let dy = 5 - i - if i < 4 { 1 } else { 0 };
            gen_box(
                self.ty,
                &self.state,
                level,
                chunk_bb,
                0,
                dy,
                2 + i,
                2,
                7 - i,
                2 + i,
                cave_air(),
                cave_air(),
                false,
            );
        }
    }
}

impl ShaftPiece for MineShaftStairs {
    /// `MineShaftStairs.addChildren` (`MineshaftPieces`).
    fn gen_children(&self, gen_ctx: &ShaftGen, list: &mut PieceList, random: &mut WorldgenRandom) {
        let bb = self.state.bounding_box;
        let depth = self.state.gen_depth;
        match self.state.orientation {
            Some(Direction::North) => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x, bb.min_y, bb.min_z - 1, Direction::North, depth,
                );
            }
            Some(Direction::South) => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x, bb.min_y, bb.max_z + 1, Direction::South, depth,
                );
            }
            Some(Direction::West) => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.min_x - 1, bb.min_y, bb.min_z, Direction::West, depth,
                );
            }
            Some(Direction::East) => {
                generate_and_add_piece(
                    gen_ctx, list, random, bb.max_x + 1, bb.min_y, bb.min_z, Direction::East, depth,
                );
            }
            _ => {}
        }
    }

    fn into_structure_piece(self: Box<Self>) -> Box<dyn StructurePiece> {
        self
    }
}

// ---------------------------------------------------------------------------
// MineshaftStructure
// ---------------------------------------------------------------------------

/// `MineshaftStructure` (`MineshaftStructure`).
pub struct MineshaftStructure {
    ty: MineshaftType,
}

impl MineshaftStructure {
    /// `MineshaftStructure.CODEC` (`MineshaftStructure`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let name = v
            .get("mineshaft_type")
            .and_then(Value::as_str)
            .ok_or("mineshaft structure without `mineshaft_type`")?;
        let ty =
            MineshaftType::from_name(name).ok_or_else(|| format!("unknown mineshaft_type {name}"))?;
        Ok(Self { ty })
    }

    /// `MineshaftStructure.generatePiecesAndAdjust`
    /// (`MineshaftStructure`).
    fn generate_pieces_and_adjust(
        &self,
        builder: &mut StructurePiecesBuilder,
        ctx: &GenerationContext,
        random: &mut WorldgenRandom,
        rs: &mut RandomState,
    ) -> i32 {
        let chunk_pos = ctx.chunk_pos;
        let west = (chunk_pos.x << 4) + 2;
        let north = (chunk_pos.z << 4) + 2;
        let room = MineShaftRoom::new(0, random, west, north, self.ty);
        let gen_ctx = ShaftGen {
            ty: self.ty,
            start_min_x: west,
            start_min_z: north,
        };
        let mut list = PieceList::new();
        // `builder.addPiece(mineShaftRoom)` before
        // `mineShaftRoom.addChildren(mineShaftRoom, builder, random)`
        // (`MineshaftStructure`): the room's box is in the collision
        // list while it expands its own children.
        let idx = list.push_pending(*room.get_bounding_box());
        room.gen_children(&gen_ctx, &mut list, random);
        list.fill(idx, Box::new(room));
        let sea_level = ctx.chunk_generator.sea_level();
        if self.ty == MineshaftType::Mesa {
            let center = list.bounding_box().get_center();
            let surface_height = ctx.chunk_generator.get_base_height(
                center.x,
                center.z,
                HeightmapType::WorldSurfaceWg,
                &ctx.height_accessor,
                rs,
            );
            let target_y_for_center = if surface_height <= sea_level {
                sea_level
            } else {
                // `Mth.randomBetweenInclusive(random, seaLevel, surfaceHeight)`.
                sea_level + random.next_int_bound(surface_height - sea_level + 1)
            };
            let dy = target_y_for_center - center.y;
            list.offset_vertically(dy);
            builder.pieces = list.into_pieces();
            dy
        } else {
            let min_y = ctx.chunk_generator.min_y();
            let dy = list.move_below_sea_level(sea_level, min_y, random, 10);
            builder.pieces = list.into_pieces();
            dy
        }
    }
}

impl StructureBehavior for MineshaftStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:mineshaft"
    }

    /// `MineshaftStructure.findGenerationPoint` (`MineshaftStructure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        random.next_double();
        let chunk_pos = ctx.chunk_pos;
        let start_pos = BlockPos::new((chunk_pos.x << 4) + 8, 50, chunk_pos.z << 4);
        let mut builder = StructurePiecesBuilder::new();
        let y_offset = self.generate_pieces_and_adjust(&mut builder, ctx, random, rs);
        Some(GenerationStub::ready(BlockPos::new(start_pos.x, start_pos.y + y_offset, start_pos.z), builder))
    }
}

#[cfg(test)]
mod tests {
    use super::can_hang_chain_below;
    use crate::structure::piece::block;

    /// A fence post covers the center column but not its whole bottom face, so
    /// vanilla's `canSupportCenter` (`Block`) hangs a chain from it
    /// while a FULL-face test does not. Observed at chunk 98,102 (1574,18,1640):
    /// vanilla took the chain branch and wrote `oak_fence` at worldY+1.
    #[test]
    fn chain_hangs_from_fence_post_but_not_air() {
        assert!(can_hang_chain_below(block("minecraft:oak_fence").default_state()));
        assert!(can_hang_chain_below(block("minecraft:oak_planks").default_state()));
        assert!(!can_hang_chain_below(block("minecraft:air").default_state()));
    }
}
