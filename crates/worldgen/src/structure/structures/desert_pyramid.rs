//! `DesertPyramidStructure`
//! (81 lines) and `DesertPyramidPiece` (435 lines): a 21x21
//! `SinglePieceStructure` plus the suspicious-sand `afterPlace` pass.

use std::cell::{Cell, RefCell};

use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, SingleThreadedRandomSource, WorldgenRandom};
use serde_json::Value;

use crate::structure::piece::{
    create_chest_at, fill_column_down, generate_box, piece_world_pos, piece_world_x,
    piece_world_y, piece_world_z, place_block_impl, rotate_state, Direction, PieceState,
    Rotation, StructurePiece,
};
use crate::random_state::RandomState;
use crate::structure::structures::igloo::shared_scattered::{
    single_piece_find_generation_point, update_height_position_to_lowest_ground_height, ScatteredBase,
};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, PiecesContainer, StructureBehavior,
    StructureLevel,
};

/// `DesertPyramidPiece.WIDTH/DEPTH` (`DesertPyramidPiece`).
pub const WIDTH: i32 = 21;
pub const DEPTH: i32 = 21;

/// `BuiltInLootTables.DESERT_PYRAMID` / `DESERT_PYRAMID_ARCHAEOLOGY`.
const LOOT_TABLE: &str = "minecraft:chests/desert_pyramid";
const ARCHAEOLOGY_LOOT_TABLE: &str = "minecraft:archaeology/desert_pyramid";

/// `BlockPos.asLong` (`BlockPos`): packed 26/12/26-bit coordinates.
fn pos_as_long(pos: BlockPos) -> i64 {
    ((pos.x as i64 & 0x3FF_FFFF) << 38)
        | ((pos.z as i64 & 0x3FF_FFFF) << 12)
        | (pos.y as i64 & 0xFFF)
}

/// `DesertPyramidPiece` (`DesertPyramidPiece`). Pieces mutate during
/// `postProcess` (`post_process` is `&self` here), so the mutable fields are
/// cells; `state()` still reports construction-time state like the other
/// pieces.
pub struct DesertPyramidPiece {
    pub base: ScatteredBase,
    /// `heightPosition` resolved on the first post-process pass.
    pub height_position: Cell<i32>,
    /// The piece's live bounding box after the ground-height shift
    /// (`ScatteredFeaturePiece`).
    pub live_bb: Cell<BoundingBox>,
    /// `hasPlacedChest` (`DesertPyramidPiece`).
    pub has_placed_chest: Cell<[bool; 4]>,
    /// `potentialSuspiciousSandWorldPositions` (`DesertPyramidPiece`).
    pub potential_suspicious_sand: RefCell<Vec<BlockPos>>,
    /// `randomCollapsedRoofPos` (`DesertPyramidPiece`).
    pub random_collapsed_roof_pos: Cell<BlockPos>,
}

impl DesertPyramidPiece {
    /// `DesertPyramidPiece(RandomSource, int west, int north)`
    /// (`DesertPyramidPiece`): 21x15x21 at floor 64, random
    /// horizontal orientation.
    pub fn new(random: &mut WorldgenRandom, west: i32, north: i32) -> Self {
        // `StructurePiece.getRandomHorizontalDirection` (`StructurePiece`)
        // = `Direction.Plane.HORIZONTAL.getRandomDirection` = `Util.getRandom`.
        let direction = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        let base = ScatteredBase::new(west, 64, north, 21, 15, 21, direction);
        Self {
            live_bb: Cell::new(base.state.bounding_box),
            base,
            height_position: Cell::new(-1),
            has_placed_chest: Cell::new([false; 4]),
            potential_suspicious_sand: RefCell::new(Vec::new()),
            random_collapsed_roof_pos: Cell::new(BlockPos::ZERO),
        }
    }

    /// The piece state with the ground-height-shifted bounding box applied
    /// (`post_process` cannot mutate `state` from `&self`).
    fn effective_state(&self) -> PieceState {
        let mut state = self.base.state.clone();
        state.bounding_box = self.live_bb.get();
        state
    }

    /// `getPotentialSuspiciousSandWorldPositions` (`DesertPyramidPiece`).
    pub fn get_potential_suspicious_sand_world_positions(&self) -> Vec<BlockPos> {
        self.potential_suspicious_sand.borrow().clone()
    }

    /// `getRandomCollapsedRoofPos` (`DesertPyramidPiece`).
    pub fn get_random_collapsed_roof_pos(&self) -> BlockPos {
        self.random_collapsed_roof_pos.get()
    }

    /// `DesertPyramidPiece.postProcess` (`DesertPyramidPiece`).
    fn generate(
        &self,
        state: &PieceState,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
    ) {
        let sandstone = block("minecraft:sandstone").default_state();
        let air = BlockState::AIR;
        let cut_sandstone = block("minecraft:cut_sandstone").default_state();
        let chiseled_sandstone = block("minecraft:chiseled_sandstone").default_state();
        let orange = block("minecraft:orange_terracotta").default_state();
        let blue = block("minecraft:blue_terracotta").default_state();
        let slab = block("minecraft:sandstone_slab").default_state();
        let width = self.base.width;
        let depth = self.base.depth;

        // `DesertPyramidPiece`: base plate + stepped pyramid.
        generate_box(state, level, chunk_bb, 0, -4, 0, width - 1, 0, depth - 1, sandstone, sandstone, false);
        for pos in 1..=9 {
            generate_box(state, level, chunk_bb, pos, pos, pos, width - 1 - pos, pos, depth - 1 - pos, sandstone, sandstone, false);
            generate_box(state, level, chunk_bb, pos + 1, pos, pos + 1, width - 2 - pos, pos, depth - 2 - pos, air, air, false);
        }
        // `DesertPyramidPiece`: foundation columns.
        for x in 0..width {
            for z in 0..depth {
                fill_column_down(state, level, sandstone, x, -5, z, chunk_bb);
            }
        }

        let stairs = block("minecraft:sandstone_stairs").default_state();
        let north_stairs = stairs.with_property("facing", "north").unwrap();
        let south_stairs = stairs.with_property("facing", "south").unwrap();
        let east_stairs = stairs.with_property("facing", "east").unwrap();
        let west_stairs = stairs.with_property("facing", "west").unwrap();

        // `DesertPyramidPiece`: towers and entrance.
        generate_box(state, level, chunk_bb, 0, 0, 0, 4, 9, 4, sandstone, air, false);
        generate_box(state, level, chunk_bb, 1, 10, 1, 3, 10, 3, sandstone, sandstone, false);
        place_block_impl(state, level, north_stairs, 2, 10, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, south_stairs, 2, 10, 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, east_stairs, 0, 10, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, west_stairs, 4, 10, 2, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, width - 5, 0, 0, width - 1, 9, 4, sandstone, air, false);
        generate_box(state, level, chunk_bb, width - 4, 10, 1, width - 2, 10, 3, sandstone, sandstone, false);
        place_block_impl(state, level, north_stairs, width - 3, 10, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, south_stairs, width - 3, 10, 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, east_stairs, width - 5, 10, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, west_stairs, width - 1, 10, 2, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, 8, 0, 0, 12, 4, 4, sandstone, air, false);
        generate_box(state, level, chunk_bb, 9, 1, 0, 11, 3, 4, air, air, false);

        // `DesertPyramidPiece`: entrance arch.
        for (x, y, z) in [(9, 1, 1), (9, 2, 1), (9, 3, 1), (10, 3, 1), (11, 3, 1), (11, 2, 1), (11, 1, 1)] {
            place_block_impl(state, level, cut_sandstone, x, y, z, chunk_bb, |_, _, _, _| true);
        }

        // `DesertPyramidPiece`: side corridors.
        generate_box(state, level, chunk_bb, 4, 1, 1, 8, 3, 3, sandstone, air, false);
        generate_box(state, level, chunk_bb, 4, 1, 2, 8, 2, 2, air, air, false);
        generate_box(state, level, chunk_bb, 12, 1, 1, 16, 3, 3, sandstone, air, false);
        generate_box(state, level, chunk_bb, 12, 1, 2, 16, 2, 2, air, air, false);

        // `DesertPyramidPiece`: inner chamber shell + windows.
        generate_box(state, level, chunk_bb, 5, 4, 5, width - 6, 4, depth - 6, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, 9, 4, 9, 11, 4, 11, air, air, false);
        generate_box(state, level, chunk_bb, 8, 1, 8, 8, 3, 8, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 12, 1, 8, 12, 3, 8, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 8, 1, 12, 8, 3, 12, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 12, 1, 12, 12, 3, 12, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 1, 1, 5, 4, 4, 11, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, width - 5, 1, 5, width - 2, 4, 11, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, 6, 7, 9, 6, 7, 11, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, width - 7, 7, 9, width - 7, 7, 11, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, 5, 5, 9, 5, 7, 11, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, width - 6, 5, 9, width - 6, 7, 11, cut_sandstone, cut_sandstone, false);
        place_block_impl(state, level, air, 5, 5, 10, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, 5, 6, 10, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, 6, 6, 10, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, width - 6, 5, 10, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, width - 6, 6, 10, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, width - 7, 6, 10, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, 2, 4, 4, 2, 6, 4, air, air, false);
        generate_box(state, level, chunk_bb, width - 3, 4, 4, width - 3, 6, 4, air, air, false);
        place_block_impl(state, level, north_stairs, 2, 4, 5, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, north_stairs, 2, 3, 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, north_stairs, width - 3, 4, 5, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, north_stairs, width - 3, 3, 4, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, 1, 1, 3, 2, 2, 3, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, width - 3, 1, 3, width - 2, 2, 3, sandstone, sandstone, false);
        place_block_impl(state, level, sandstone, 1, 1, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sandstone, width - 2, 1, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, slab, 1, 2, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, slab, width - 2, 2, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, west_stairs, 2, 1, 2, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, east_stairs, width - 3, 1, 2, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, 4, 3, 5, 4, 3, 17, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, width - 5, 3, 5, width - 5, 3, 17, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, 3, 1, 5, 4, 2, 16, air, air, false);
        generate_box(state, level, chunk_bb, width - 6, 1, 5, width - 5, 2, 16, air, air, false);

        // `DesertPyramidPiece`: chiseled pillars.
        for z in (5..=17).step_by(2) {
            place_block_impl(state, level, cut_sandstone, 4, 1, z, chunk_bb, |_, _, _, _| true);
            place_block_impl(state, level, chiseled_sandstone, 4, 2, z, chunk_bb, |_, _, _, _| true);
            place_block_impl(state, level, cut_sandstone, width - 5, 1, z, chunk_bb, |_, _, _, _| true);
            place_block_impl(state, level, chiseled_sandstone, width - 5, 2, z, chunk_bb, |_, _, _, _| true);
        }

        // `DesertPyramidPiece`: floor pattern.
        for (x, y, z, st) in [
            (10, 0, 7, orange), (10, 0, 8, orange), (9, 0, 9, orange), (11, 0, 9, orange),
            (8, 0, 10, orange), (12, 0, 10, orange), (7, 0, 10, orange), (13, 0, 10, orange),
            (9, 0, 11, orange), (11, 0, 11, orange), (10, 0, 12, orange), (10, 0, 13, orange),
            (10, 0, 10, blue),
        ] {
            place_block_impl(state, level, st, x, y, z, chunk_bb, |_, _, _, _| true);
        }

        // `DesertPyramidPiece`: side wall decoration (the outer
        // loop steps `x` from 0 to `width - 1`).
        for x in [0, width - 1] {
            for (y, z1, z2, z3) in [
                (2, cut_sandstone, orange, cut_sandstone),
                (3, cut_sandstone, orange, cut_sandstone),
                (4, orange, chiseled_sandstone, orange),
                (5, cut_sandstone, orange, cut_sandstone),
                (6, orange, chiseled_sandstone, orange),
                (7, orange, orange, orange),
                (8, cut_sandstone, cut_sandstone, cut_sandstone),
            ] {
                place_block_impl(state, level, z1, x, y, 1, chunk_bb, |_, _, _, _| true);
                place_block_impl(state, level, z2, x, y, 2, chunk_bb, |_, _, _, _| true);
                place_block_impl(state, level, z3, x, y, 3, chunk_bb, |_, _, _, _| true);
            }
        }

        // `DesertPyramidPiece`: pillar bands on the z = 0 face at
        // x = 2 and x = width - 3 (the loop steps by `width - 3 - 2`).
        let mut band_x = 2;
        while band_x <= width - 3 {
            for (dx, y, st) in [
                (-1, 2, cut_sandstone), (0, 2, orange), (1, 2, cut_sandstone),
                (-1, 3, cut_sandstone), (0, 3, orange), (1, 3, cut_sandstone),
                (-1, 4, orange), (0, 4, chiseled_sandstone), (1, 4, orange),
                (-1, 5, cut_sandstone), (0, 5, orange), (1, 5, cut_sandstone),
                (-1, 6, orange), (0, 6, chiseled_sandstone), (1, 6, orange),
                (-1, 7, orange), (0, 7, orange), (1, 7, orange),
                (-1, 8, cut_sandstone), (0, 8, cut_sandstone), (1, 8, cut_sandstone),
            ] {
                place_block_impl(state, level, st, band_x + dx, y, 0, chunk_bb, |_, _, _, _| true);
            }
            band_x += width - 3 - 2;
        }

        // `DesertPyramidPiece`: lintel.
        generate_box(state, level, chunk_bb, 8, 4, 0, 12, 6, 0, cut_sandstone, cut_sandstone, false);
        place_block_impl(state, level, air, 8, 6, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, air, 12, 6, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, orange, 9, 5, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, chiseled_sandstone, 10, 5, 0, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, orange, 11, 5, 0, chunk_bb, |_, _, _, _| true);

        // `DesertPyramidPiece`: treasure chamber + TNT trap.
        generate_box(state, level, chunk_bb, 8, -14, 8, 12, -11, 12, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 8, -10, 8, 12, -10, 12, chiseled_sandstone, chiseled_sandstone, false);
        generate_box(state, level, chunk_bb, 8, -9, 8, 12, -9, 12, cut_sandstone, cut_sandstone, false);
        generate_box(state, level, chunk_bb, 8, -8, 8, 12, -1, 12, sandstone, sandstone, false);
        generate_box(state, level, chunk_bb, 9, -11, 9, 11, -1, 11, air, air, false);
        place_block_impl(state, level, block("minecraft:stone_pressure_plate").default_state(), 10, -11, 10, chunk_bb, |_, _, _, _| true);
        generate_box(state, level, chunk_bb, 9, -13, 9, 11, -13, 11, block("minecraft:tnt").default_state(), air, false);
        for (x, y, z, st) in [
            (8, -11, 10, air), (8, -10, 10, air), (7, -10, 10, chiseled_sandstone), (7, -11, 10, cut_sandstone),
            (12, -11, 10, air), (12, -10, 10, air), (13, -10, 10, chiseled_sandstone), (13, -11, 10, cut_sandstone),
            (10, -11, 8, air), (10, -10, 8, air), (10, -10, 7, chiseled_sandstone), (10, -11, 7, cut_sandstone),
            (10, -11, 12, air), (10, -10, 12, air), (10, -10, 13, chiseled_sandstone), (10, -11, 13, cut_sandstone),
        ] {
            place_block_impl(state, level, st, x, y, z, chunk_bb, |_, _, _, _| true);
        }

        // `DesertPyramidPiece`: one chest per horizontal
        // direction until four are placed.
        for direction in Direction::PLANE_HORIZONTAL {
            let idx = direction.get_2d_data_value() as usize;
            if !self.has_placed_chest.get()[idx] {
                let (dx, _, dz) = direction.step();
                let pos = piece_world_pos(state, 10 + dx * 2, -11, 10 + dz * 2);
                let placed = create_chest_at(state, level, chunk_bb, random, pos, LOOT_TABLE, None);
                let mut flags = self.has_placed_chest.get();
                flags[idx] = placed;
                self.has_placed_chest.set(flags);
            }
        }

        self.add_cellar(state, level, chunk_bb);
    }

    /// `addCellar` (`DesertPyramidPiece`).
    fn add_cellar(&self, state: &PieceState, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox) {
        let room_center = BlockPos::new(16, -4, 13);
        self.add_cellar_stairs(state, room_center, level, chunk_bb);
        self.add_cellar_room(state, room_center, level, chunk_bb);
    }

    /// `addCellarStairs` (`DesertPyramidPiece`).
    fn add_cellar_stairs(&self, state: &PieceState, room_center: BlockPos, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox) {
        let (x, y, z) = (room_center.x, room_center.y, room_center.z);
        let stairs = block("minecraft:sandstone_stairs").default_state();
        let rotated = rotate_state(stairs, Rotation::CounterClockwise90);
        place_block_impl(state, level, rotated, 13, -1, 17, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, rotated, 14, -2, 17, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, rotated, 15, -3, 17, chunk_bb, |_, _, _, _| true);
        let sand = block("minecraft:sand").default_state();
        let sandstone = block("minecraft:sandstone").default_state();
        let variant = level.random().next_boolean();
        place_block_impl(state, level, sand, x - 4, y + 4, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x - 3, y + 4, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x - 2, y + 4, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x - 1, y + 4, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x, y + 4, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x - 2, y + 3, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, if variant { sand } else { sandstone }, x - 1, y + 3, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, if !variant { sand } else { sandstone }, x, y + 3, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x - 1, y + 2, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sandstone, x, y + 2, z + 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, sand, x, y + 1, z + 4, chunk_bb, |_, _, _, _| true);
    }

    /// `addCellarRoom` (`DesertPyramidPiece`).
    fn add_cellar_room(&self, state: &PieceState, room_center: BlockPos, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox) {
        let (x, y, z) = (room_center.x, room_center.y, room_center.z);
        let cut = block("minecraft:cut_sandstone").default_state();
        let chis = block("minecraft:chiseled_sandstone").default_state();
        generate_box(state, level, chunk_bb, x - 3, y + 1, z - 3, x - 3, y + 1, z + 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x + 3, y + 1, z - 3, x + 3, y + 1, z + 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x - 3, y + 1, z - 3, x + 3, y + 1, z - 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x - 3, y + 1, z + 3, x + 3, y + 1, z + 3, cut, cut, true);
        generate_box(state, level, chunk_bb, x - 3, y + 2, z - 3, x - 3, y + 2, z + 2, chis, chis, true);
        generate_box(state, level, chunk_bb, x + 3, y + 2, z - 3, x + 3, y + 2, z + 2, chis, chis, true);
        generate_box(state, level, chunk_bb, x - 3, y + 2, z - 3, x + 3, y + 2, z - 2, chis, chis, true);
        generate_box(state, level, chunk_bb, x - 3, y + 2, z + 3, x + 3, y + 2, z + 3, chis, chis, true);
        generate_box(state, level, chunk_bb, x - 3, -1, z - 3, x - 3, -1, z + 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x + 3, -1, z - 3, x + 3, -1, z + 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x - 3, -1, z - 3, x + 3, -1, z - 2, cut, cut, true);
        generate_box(state, level, chunk_bb, x - 3, -1, z + 3, x + 3, -1, z + 3, cut, cut, true);
        self.place_sand_box(state, x - 2, y + 1, z - 2, x + 2, y + 3, z + 2);
        self.place_collapsed_roof(state, level, chunk_bb, x - 2, y + 4, z - 2, x + 2, z + 2);
        let orange = block("minecraft:orange_terracotta").default_state();
        let blue = block("minecraft:blue_terracotta").default_state();
        place_block_impl(state, level, blue, x, y, z, chunk_bb, |_, _, _, _| true);
        // Same write order as `addCellarRoom` (`DesertPyramidPiece`);
        // `placeSand` only records candidates, interleaved where vanilla calls it.
        for (dx, dz) in [(1, -1), (1, 1), (-1, -1), (-1, 1), (2, 0), (-2, 0), (0, 2), (0, -2), (3, 0)] {
            place_block_impl(state, level, orange, x + dx, y, z + dz, chunk_bb, |_, _, _, _| true);
        }
        self.place_sand(state, x + 3, y + 1, z);
        self.place_sand(state, x + 3, y + 2, z);
        place_block_impl(state, level, cut, x + 4, y + 1, z, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, chis, x + 4, y + 2, z, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, orange, x - 3, y, z, chunk_bb, |_, _, _, _| true);
        self.place_sand(state, x - 3, y + 1, z);
        self.place_sand(state, x - 3, y + 2, z);
        place_block_impl(state, level, cut, x - 4, y + 1, z, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, chis, x - 4, y + 2, z, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, orange, x, y, z + 3, chunk_bb, |_, _, _, _| true);
        self.place_sand(state, x, y + 1, z + 3);
        self.place_sand(state, x, y + 2, z + 3);
        place_block_impl(state, level, orange, x, y, z - 3, chunk_bb, |_, _, _, _| true);
        self.place_sand(state, x, y + 1, z - 3);
        self.place_sand(state, x, y + 2, z - 3);
        place_block_impl(state, level, cut, x, y + 1, z - 4, chunk_bb, |_, _, _, _| true);
        place_block_impl(state, level, chis, x, -2, z - 4, chunk_bb, |_, _, _, _| true);
    }

    /// `placeSand` (`DesertPyramidPiece`).
    fn place_sand(&self, state: &PieceState, x: i32, y: i32, z: i32) {
        self.potential_suspicious_sand
            .borrow_mut()
            .push(piece_world_pos(state, x, y, z));
    }

    /// `placeSandBox` (`DesertPyramidPiece`).
    fn place_sand_box(&self, state: &PieceState, x0: i32, y0: i32, z0: i32, x1: i32, y1: i32, z1: i32) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    self.place_sand(state, x, y, z);
                }
            }
        }
    }

    /// `placeCollapsedRoofPiece` (`DesertPyramidPiece`).
    fn place_collapsed_roof_piece(&self, state: &PieceState, level: &mut dyn StructureLevel, x: i32, y: i32, z: i32, chunk_bb: &BoundingBox) {
        let st = if level.random().next_float() < 0.33 {
            block("minecraft:sandstone").default_state()
        } else {
            block("minecraft:sand").default_state()
        };
        place_block_impl(state, level, st, x, y, z, chunk_bb, |_, _, _, _| true);
    }

    /// `placeCollapsedRoof` (`DesertPyramidPiece`).
    fn place_collapsed_roof(&self, state: &PieceState, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox, x0: i32, y0: i32, z0: i32, x1: i32, z1: i32) {
        for x in x0..=x1 {
            for z in z0..=z1 {
                self.place_collapsed_roof_piece(state, level, x, y0, z, chunk_bb);
            }
        }
        // `RandomSource.createThreadLocalInstance(level.getSeed())`
        // (`DesertPyramidPiece`) → `SingleThreadedRandomSource`.
        let anchor = piece_world_pos(state, x0, y0, z0);
        let mut random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(level.seed()))
            .fork_positional()
            .at(anchor.x, anchor.y, anchor.z);
        let roof_x = crate::feature::Rng::next_int_between(&mut random, x0, x1);
        let roof_z = crate::feature::Rng::next_int_between(&mut random, z0, z1);
        self.random_collapsed_roof_pos.set(BlockPos::new(
            piece_world_x(state, roof_x, roof_z),
            piece_world_y(state, y0),
            piece_world_z(state, roof_x, roof_z),
        ));
    }
}

impl StructurePiece for DesertPyramidPiece {
    fn state(&self) -> &PieceState {
        &self.base.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.base.state
    }

    fn live_bounding_box(&self) -> BoundingBox {
        self.live_bb.get()
    }

    /// `StructurePieceType.DESERT_PYRAMID_PIECE` (`StructurePieceType`).
    fn get_type_name(&self) -> &'static str {
        "TeDP"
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
        self.post_process_pass(level, random, chunk_bb);
    }
}

impl DesertPyramidPiece {
    /// `DesertPyramidPiece.postProcess` (`DesertPyramidPiece`):
    /// `updateHeightPositionToLowestGroundHeight(level, -random.nextInt(3))`. The
    /// argument is evaluated on EVERY pass, before the call returns early for an
    /// already-resolved height (`ScatteredFeaturePiece`), so each chunk's
    /// pass draws it and the chest loot seeds after it depend on that.
    fn post_process_pass(&self, level: &mut dyn StructureLevel, random: &mut WorldgenRandom, chunk_bb: &BoundingBox) {
        let offset = -random.next_int_bound(3);
        if self.height_position.get() < 0 {
            let mut state = self.effective_state();
            let mut height_position = self.height_position.get();
            if !update_height_position_to_lowest_ground_height(
                &mut state,
                &mut height_position,
                level,
                offset,
            ) {
                return;
            }
            self.height_position.set(height_position);
            self.live_bb.set(state.bounding_box);
        }
        self.generate(&self.effective_state(), level, random, chunk_bb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::test_support::TestLevel;

    /// `DesertPyramidPiece.postProcess` evaluates `-random.nextInt(3)` on EVERY pass, before
    /// `updateHeightPositionToLowestGroundHeight` returns early once the height is set
    /// (`DesertPyramidPiece`, `ScatteredFeaturePiece`), so the second chunk's pass also draws it and
    /// the chest loot seeds that follow depend on it.
    #[test]
    fn every_post_process_pass_draws_the_height_offset() {
        let mut build = WorldgenRandom::new(RandomSource::create(3));
        let piece = DesertPyramidPiece::new(&mut build, 0, 0);
        let mut level = TestLevel::new(1);
        let bb = BoundingBox::infinite();
        let mut first = WorldgenRandom::new(RandomSource::create(10));
        piece.post_process_pass(&mut level, &mut first, &bb);
        assert!(piece.height_position.get() >= 0, "the first pass resolved the height");

        // Second pass: one `nextInt(3)`, then the same placement as a pass without the offset draw.
        let mut second = WorldgenRandom::new(RandomSource::create(11));
        piece.post_process_pass(&mut level, &mut second, &bb);
        let mut expected = WorldgenRandom::new(RandomSource::create(11));
        expected.next_int_bound(3);
        piece.generate(&piece.effective_state(), &mut level, &mut expected, &bb);
        assert_eq!(second.next_long(), expected.next_long(), "pass two must draw the offset before generating");
    }
}

/// `DesertPyramidStructure` (`DesertPyramidStructure`): the
/// `SinglePieceStructure` ctor `super(DesertPyramidPiece::new, 21, 21, settings)`
/// (`DesertPyramidStructure`).
pub struct DesertPyramidStructure;

impl DesertPyramidStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }

    /// `DesertPyramidStructure.placeSuspiciousSand`
    /// (`DesertPyramidStructure`): block + brushable loot table
    /// seeded with `pos.asLong()`.
    fn place_suspicious_sand(chunk_bb: &BoundingBox, level: &mut dyn StructureLevel, pos: BlockPos) {
        if chunk_bb.is_inside_pos(pos) {
            level.set_block_state(pos, block("minecraft:suspicious_sand").default_state());
            level.set_loot_block_entity(pos, ARCHAEOLOGY_LOOT_TABLE, pos_as_long(pos));
        }
    }
}

impl StructureBehavior for DesertPyramidStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:desert_pyramid"
    }

    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        single_piece_find_generation_point(
            |random, x, z| Box::new(DesertPyramidPiece::new(random, x, z)),
            WIDTH,
            DEPTH,
            ctx,
            random,
            rs,
        )
    }

    /// `DesertPyramidStructure.afterPlace` (`DesertPyramidStructure`):
    /// gather every piece's suspicious-sand candidates plus its collapsed-roof
    /// position, shuffle with a positional random and replace `5..8` picks.
    fn after_place(
        &self,
        level: &mut dyn StructureLevel,
        _random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        pieces: &PiecesContainer,
    ) {
        // `SortedArraySet.create(Vec3i::compareTo)` (`DesertPyramidStructure`):
        // sorted by (y, z, x) — `Vec3i.compareTo`.
        let mut unique_sand: Vec<BlockPos> = Vec::new();
        let mut roof_positions: Vec<BlockPos> = Vec::new();
        for piece in pieces.pieces() {
            if piece.get_type_name() != "TeDP" {
                continue;
            }
            // Re-derive the candidate set deterministically: the piece records
            // world positions during postProcess via `getWorldPos`
            // (`DesertPyramidPiece`), which is a pure function of
            // the piece's orientation — replaying it here avoids a downcast.
            // The live box: `postProcess` has already moved it (`DesertPyramidPiece`).
            let mut live = piece.state().clone();
            live.bounding_box = piece.live_bounding_box();
            let state = &live;
            let room = BlockPos::new(16, -4, 13);
            for dy in 1..=3 {
                for dx in -2..=2 {
                    for dz in -2..=2 {
                        unique_sand.push(piece_world_pos(state, room.x + dx, room.y + dy, room.z + dz));
                    }
                }
            }
            for (dx, dz) in [(3, 0), (-3, 0), (0, 3), (0, -3)] {
                unique_sand.push(piece_world_pos(state, room.x + dx, room.y + 1, room.z + dz));
                unique_sand.push(piece_world_pos(state, room.x + dx, room.y + 2, room.z + dz));
            }
            // `placeCollapsedRoof` anchor (`DesertPyramidPiece`).
            let anchor = piece_world_pos(state, 14, 0, 11);
            let mut roof_random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(level.seed()))
                .fork_positional()
                .at(anchor.x, anchor.y, anchor.z);
            let roof_x = crate::feature::Rng::next_int_between(&mut roof_random, 14, 18);
            let roof_z = crate::feature::Rng::next_int_between(&mut roof_random, 11, 15);
            roof_positions.push(BlockPos::new(
                piece_world_x(state, roof_x, roof_z),
                piece_world_y(state, 0),
                piece_world_z(state, roof_x, roof_z),
            ));
        }
        for pos in roof_positions {
            Self::place_suspicious_sand(chunk_bb, level, pos);
        }

        unique_sand.sort_by_key(|p| (p.y, p.z, p.x));
        unique_sand.dedup();
        let mut shuffled: Vec<BlockPos> = unique_sand.clone();
        // `RandomSource.createThreadLocalInstance(level.getSeed())`
        // (`DesertPyramidStructure`).
        // `pieces.calculateBoundingBox()` over the live boxes (`DesertPyramidStructure`).
        let live_boxes: Vec<BoundingBox> = pieces.pieces().iter().map(|p| p.live_bounding_box()).collect();
        let center = crate::structure::piece::create_bounding_box(&live_boxes).get_center();
        let mut positional_random =
            RandomSource::SingleThreaded(SingleThreadedRandomSource::new(level.seed()))
                .fork_positional()
                .at(center.x, center.y, center.z);
        // `Util.shuffle` (`Util`).
        for i in (2..=shuffled.len()).rev() {
            let swap_to = positional_random.next_int_bound(i as i32) as usize;
            shuffled.swap(i - 1, swap_to);
        }
        // `positionalRandom.nextInt(5, 8)` = `5 + nextInt(3)` (`RandomSource`).
        let mut to_place = (unique_sand.len() as i32).min(positional_random.next_int_bound(8 - 5) + 5);
        for pos in shuffled {
            if to_place > 0 {
                to_place -= 1;
                Self::place_suspicious_sand(chunk_bb, level, pos);
            } else if chunk_bb.is_inside_pos(pos) {
                level.set_block_state(pos, block("minecraft:sand").default_state());
            }
        }
    }
}
