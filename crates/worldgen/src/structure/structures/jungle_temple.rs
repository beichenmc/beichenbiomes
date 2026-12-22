//! `JungleTempleStructure`
//! (19 lines) and `JungleTemplePiece` (368 lines): a 12x15
//! `SinglePieceStructure` with a mossy-cobblestone `BlockSelector` and the
//! trap/piston redstone puzzle.

use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::structures::igloo::shared_scattered::{
    single_piece_find_generation_point, update_average_ground_height, ScatteredBase,
};
use crate::structure::piece::{
    create_chest, create_dispenser, generate_air_box, generate_box_selector, place_block_impl,
    BlockSelector, Direction, PieceState, StructurePiece,
};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, StructureBehavior, StructureLevel,
};

/// `JungleTemplePiece.WIDTH/DEPTH` (`JungleTemplePiece`).
pub const WIDTH: i32 = 12;
pub const DEPTH: i32 = 15;

const MAIN_CHEST: &str = "minecraft:chests/jungle_temple";
const DISPENSER: &str = "minecraft:chests/jungle_temple_dispenser";

/// `JungleTemplePiece.MossStoneSelector` (`JungleTemplePiece`).
pub struct MossStoneSelector {
    /// `this.next` (`StructurePiece.BlockSelector`).
    next: BlockState,
}

impl MossStoneSelector {
    pub fn new() -> Self {
        Self { next: BlockState::AIR }
    }
}

impl Default for MossStoneSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockSelector for MossStoneSelector {
    /// `next` (`JungleTemplePiece`): 40% cobblestone else mossy.
    fn next(
        &mut self,
        random: &mut WorldgenRandom,
        _world_x: i32,
        _world_y: i32,
        _world_z: i32,
        _is_edge: bool,
    ) {
        self.next = if random.next_float() < 0.4 {
            block("minecraft:cobblestone").default_state()
        } else {
            block("minecraft:mossy_cobblestone").default_state()
        };
    }

    fn get_next(&self) -> BlockState {
        self.next
    }
}

/// `JungleTemplePiece` (`JungleTemplePiece`).
pub struct JungleTemplePiece {
    pub base: ScatteredBase,
    /// `heightPosition` resolved on the first post-process pass.
    pub height_position: std::cell::Cell<i32>,
    /// The piece's live bounding box after the ground-height shift.
    pub live_bb: std::cell::Cell<BoundingBox>,
    /// `placedMainChest` (`JungleTemplePiece`).
    pub placed_main_chest: std::cell::Cell<bool>,
    /// `placedHiddenChest` (`JungleTemplePiece`).
    pub placed_hidden_chest: std::cell::Cell<bool>,
    /// `placedTrap1` (`JungleTemplePiece`).
    pub placed_trap1: std::cell::Cell<bool>,
    /// `placedTrap2` (`JungleTemplePiece`).
    pub placed_trap2: std::cell::Cell<bool>,
}

impl JungleTemplePiece {
    /// `JungleTemplePiece(RandomSource, int west, int north)`
    /// (`JungleTemplePiece`): 12x10x15 at floor 64.
    pub fn new(random: &mut WorldgenRandom, west: i32, north: i32) -> Self {
        let direction = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        let base = ScatteredBase::new(west, 64, north, 12, 10, 15, direction);
        Self {
            live_bb: std::cell::Cell::new(base.state.bounding_box),
            base,
            height_position: std::cell::Cell::new(-1),
            placed_main_chest: std::cell::Cell::new(false),
            placed_hidden_chest: std::cell::Cell::new(false),
            placed_trap1: std::cell::Cell::new(false),
            placed_trap2: std::cell::Cell::new(false),
        }
    }

    /// The piece state with the ground-height-shifted bounding box applied.
    fn effective_state(&self) -> PieceState {
        let mut state = self.base.state.clone();
        state.bounding_box = self.live_bb.get();
        state
    }

    /// `JungleTemplePiece.postProcess` (`JungleTemplePiece`).
    fn generate(&self, state: &PieceState, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox, random: &mut WorldgenRandom) {
        let width = self.base.width;
        let depth = self.base.depth;
        let air = BlockState::AIR;
        let mossy = block("minecraft:mossy_cobblestone").default_state();

        // `JungleTemplePiece`: shell.
        generate_box_selector(state, level, chunk_bb, 0, -4, 0, width - 1, 0, depth - 1, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 2, 1, 2, 9, 2, 2, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 2, 1, 12, 9, 2, 12, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 2, 1, 3, 2, 2, 11, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 9, 1, 3, 9, 2, 11, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 1, 3, 1, 10, 6, 1, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 1, 3, 13, 10, 6, 13, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 1, 3, 2, 1, 6, 12, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 10, 3, 2, 10, 6, 12, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 2, 3, 2, 9, 3, 12, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 2, 6, 2, 9, 6, 12, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 3, 7, 3, 8, 7, 11, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 4, 8, 4, 7, 8, 10, false, random, &mut MossStoneSelector::new());

        // `JungleTemplePiece`: hollow interior.
        generate_air_box(state, level, chunk_bb, 3, 1, 3, 8, 2, 11);
        generate_air_box(state, level, chunk_bb, 4, 3, 6, 7, 3, 9);
        generate_air_box(state, level, chunk_bb, 2, 4, 2, 9, 5, 12);
        generate_air_box(state, level, chunk_bb, 4, 6, 5, 7, 6, 9);
        generate_air_box(state, level, chunk_bb, 5, 7, 6, 6, 7, 8);
        generate_air_box(state, level, chunk_bb, 5, 1, 2, 6, 2, 2);
        generate_air_box(state, level, chunk_bb, 5, 2, 12, 6, 2, 12);
        generate_air_box(state, level, chunk_bb, 5, 5, 1, 6, 5, 1);
        generate_air_box(state, level, chunk_bb, 5, 5, 13, 6, 5, 13);
        for (x, z) in [(1, 5), (10, 5), (1, 9), (10, 9)] {
            place_block_impl(state, level, air, x, 5, z, chunk_bb, |_, _, _, _| true);
        }

        // `JungleTemplePiece`: roof posts every 14 on z.
        for z in (0..=14).step_by(14) {
            for x in [2, 4, 7, 9] {
                generate_box_selector(state, level, chunk_bb, x, 4, z, x, 5, z, false, random, &mut MossStoneSelector::new());
            }
        }
        generate_box_selector(state, level, chunk_bb, 5, 6, 0, 6, 6, 0, false, random, &mut MossStoneSelector::new());

        // `JungleTemplePiece`: side posts.
        for x in (0..=11).step_by(11) {
            for z in (2..=12).step_by(2) {
                generate_box_selector(state, level, chunk_bb, x, 4, z, x, 5, z, false, random, &mut MossStoneSelector::new());
            }
            generate_box_selector(state, level, chunk_bb, x, 6, 5, x, 6, 5, false, random, &mut MossStoneSelector::new());
            generate_box_selector(state, level, chunk_bb, x, 6, 9, x, 6, 9, false, random, &mut MossStoneSelector::new());
        }

        // `JungleTemplePiece`: corner pillars.
        for (x, z) in [(2, 2), (9, 2), (2, 12), (9, 12)] {
            generate_box_selector(state, level, chunk_bb, x, 7, z, x, 9, z, false, random, &mut MossStoneSelector::new());
        }
        for (x, z) in [(4, 4), (7, 4), (4, 10), (7, 10)] {
            generate_box_selector(state, level, chunk_bb, x, 9, z, x, 9, z, false, random, &mut MossStoneSelector::new());
        }
        generate_box_selector(state, level, chunk_bb, 5, 9, 7, 6, 9, 7, false, random, &mut MossStoneSelector::new());

        // `JungleTemplePiece`: stairs.
        let stairs = block("minecraft:cobblestone_stairs").default_state();
        let east_stairs = stairs.with_property("facing", "east").unwrap();
        let west_stairs = stairs.with_property("facing", "west").unwrap();
        let south_stairs = stairs.with_property("facing", "south").unwrap();
        let north_stairs = stairs.with_property("facing", "north").unwrap();
        place_bb(state, level, chunk_bb, north_stairs, 5, 9, 6);
        place_bb(state, level, chunk_bb, north_stairs, 6, 9, 6);
        place_bb(state, level, chunk_bb, south_stairs, 5, 9, 8);
        place_bb(state, level, chunk_bb, south_stairs, 6, 9, 8);
        place_bb(state, level, chunk_bb, north_stairs, 4, 0, 0);
        place_bb(state, level, chunk_bb, north_stairs, 5, 0, 0);
        place_bb(state, level, chunk_bb, north_stairs, 6, 0, 0);
        place_bb(state, level, chunk_bb, north_stairs, 7, 0, 0);
        place_bb(state, level, chunk_bb, north_stairs, 4, 1, 8);
        place_bb(state, level, chunk_bb, north_stairs, 4, 2, 9);
        place_bb(state, level, chunk_bb, north_stairs, 4, 3, 10);
        place_bb(state, level, chunk_bb, north_stairs, 7, 1, 8);
        place_bb(state, level, chunk_bb, north_stairs, 7, 2, 9);
        place_bb(state, level, chunk_bb, north_stairs, 7, 3, 10);
        generate_box_selector(state, level, chunk_bb, 4, 1, 9, 4, 1, 9, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 7, 1, 9, 7, 1, 9, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 4, 1, 10, 7, 2, 10, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 5, 4, 5, 6, 4, 5, false, random, &mut MossStoneSelector::new());
        place_bb(state, level, chunk_bb, east_stairs, 4, 4, 5);
        place_bb(state, level, chunk_bb, west_stairs, 7, 4, 5);

        // `JungleTemplePiece`: descending staircase.
        for i in 0..4 {
            place_bb(state, level, chunk_bb, south_stairs, 5, -i, 6 + i);
            place_bb(state, level, chunk_bb, south_stairs, 6, -i, 6 + i);
            generate_air_box(state, level, chunk_bb, 5, -i, 7 + i, 6, -i, 9 + i);
        }

        // `JungleTemplePiece`: hidden room volume.
        generate_air_box(state, level, chunk_bb, 1, -3, 12, 10, -1, 13);
        generate_air_box(state, level, chunk_bb, 1, -3, 1, 3, -1, 13);
        generate_air_box(state, level, chunk_bb, 1, -3, 1, 9, -1, 5);

        // `JungleTemplePiece`: room floor.
        for z in (1..=13).step_by(2) {
            generate_box_selector(state, level, chunk_bb, 1, -3, z, 1, -2, z, false, random, &mut MossStoneSelector::new());
        }
        for z in (2..=12).step_by(2) {
            generate_box_selector(state, level, chunk_bb, 1, -1, z, 3, -1, z, false, random, &mut MossStoneSelector::new());
        }
        generate_box_selector(state, level, chunk_bb, 2, -2, 1, 5, -2, 1, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 7, -2, 1, 9, -2, 1, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 6, -3, 1, 6, -3, 1, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 6, -1, 1, 6, -1, 1, false, random, &mut MossStoneSelector::new());

        // `JungleTemplePiece`: tripwire trap 1.
        place_bb(state, level, chunk_bb, 
            block("minecraft:tripwire_hook").default_state().with_property("facing", "east").unwrap().with_property("attached", "true").unwrap(),
            1, -3, 8,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:tripwire_hook").default_state().with_property("facing", "west").unwrap().with_property("attached", "true").unwrap(),
            4, -3, 8,
        );
        let tripwire = block("minecraft:tripwire").default_state()
            .with_property("east", "true").unwrap()
            .with_property("west", "true").unwrap()
            .with_property("attached", "true").unwrap();
        place_bb(state, level, chunk_bb, tripwire, 2, -3, 8);
        place_bb(state, level, chunk_bb, tripwire, 3, -3, 8);

        // `JungleTemplePiece`: redstone line to trap 1.
        let redstone_ns = block("minecraft:redstone_wire").default_state()
            .with_property("north", "side").unwrap()
            .with_property("south", "side").unwrap();
        for z in (2..=7).rev() {
            place_bb(state, level, chunk_bb, redstone_ns, 5, -3, z);
        }
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state().with_property("north", "side").unwrap().with_property("west", "side").unwrap(),
            5, -3, 1,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state().with_property("east", "side").unwrap().with_property("west", "side").unwrap(),
            4, -3, 1,
        );
        place_bb(state, level, chunk_bb, mossy, 3, -3, 1);
        if !self.placed_trap1.get() {
            let placed = create_dispenser(state, level, chunk_bb, random, 3, -2, 1, Direction::North, DISPENSER);
            self.placed_trap1.set(placed);
        }
        place_bb(state, level, chunk_bb, 
            block("minecraft:vine").default_state().with_property("south", "true").unwrap(),
            3, -2, 2,
        );

        // `JungleTemplePiece`: redstone line to trap 2.
        place_bb(state, level, chunk_bb, 
            block("minecraft:tripwire_hook").default_state().with_property("facing", "north").unwrap().with_property("attached", "true").unwrap(),
            7, -3, 1,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:tripwire_hook").default_state().with_property("facing", "south").unwrap().with_property("attached", "true").unwrap(),
            7, -3, 5,
        );
        let tripwire_ns = block("minecraft:tripwire").default_state()
            .with_property("north", "true").unwrap()
            .with_property("south", "true").unwrap()
            .with_property("attached", "true").unwrap();
        place_bb(state, level, chunk_bb, tripwire_ns, 7, -3, 2);
        place_bb(state, level, chunk_bb, tripwire_ns, 7, -3, 3);
        place_bb(state, level, chunk_bb, tripwire_ns, 7, -3, 4);
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state().with_property("east", "side").unwrap().with_property("west", "side").unwrap(),
            8, -3, 6,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state().with_property("west", "side").unwrap().with_property("south", "side").unwrap(),
            9, -3, 6,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state().with_property("north", "side").unwrap().with_property("south", "up").unwrap(),
            9, -3, 5,
        );
        place_bb(state, level, chunk_bb, mossy, 9, -3, 4);
        place_bb(state, level, chunk_bb, redstone_ns, 9, -2, 4);
        if !self.placed_trap2.get() {
            let placed = create_dispenser(state, level, chunk_bb, random, 9, -2, 3, Direction::West, DISPENSER);
            self.placed_trap2.set(placed);
        }
        place_bb(state, level, chunk_bb, 
            block("minecraft:vine").default_state().with_property("east", "true").unwrap(),
            8, -1, 3,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:vine").default_state().with_property("east", "true").unwrap(),
            8, -2, 3,
        );

        // `JungleTemplePiece`: main chest and mossy cluster.
        if !self.placed_main_chest.get() {
            let placed = create_chest(state, level, chunk_bb, random, 8, -3, 3, MAIN_CHEST);
            self.placed_main_chest.set(placed);
        }
        for (x, y, z) in [(9, -3, 2), (8, -3, 1), (4, -3, 5), (5, -2, 5), (5, -1, 5), (6, -3, 5), (7, -2, 5), (7, -1, 5), (8, -3, 5)] {
            place_bb(state, level, chunk_bb, mossy, x, y, z);
        }
        generate_box_selector(state, level, chunk_bb, 9, -1, 1, 9, -1, 5, false, random, &mut MossStoneSelector::new());

        // `JungleTemplePiece`: piston room.
        generate_air_box(state, level, chunk_bb, 8, -3, 8, 10, -1, 10);
        for x in 8..=10 {
            place_bb(state, level, chunk_bb, block("minecraft:chiseled_stone_bricks").default_state(), x, -2, 11);
        }
        let lever = block("minecraft:lever").default_state()
            .with_property("facing", "north").unwrap()
            .with_property("face", "wall").unwrap();
        for x in 8..=10 {
            place_bb(state, level, chunk_bb, lever, x, -2, 12);
        }
        generate_box_selector(state, level, chunk_bb, 8, -3, 8, 8, -3, 10, false, random, &mut MossStoneSelector::new());
        generate_box_selector(state, level, chunk_bb, 10, -3, 8, 10, -3, 10, false, random, &mut MossStoneSelector::new());
        place_bb(state, level, chunk_bb, mossy, 10, -2, 9);
        place_bb(state, level, chunk_bb, redstone_ns, 8, -2, 9);
        place_bb(state, level, chunk_bb, redstone_ns, 8, -2, 10);
        place_bb(state, level, chunk_bb, 
            block("minecraft:redstone_wire").default_state()
                .with_property("north", "side").unwrap()
                .with_property("south", "side").unwrap()
                .with_property("east", "side").unwrap()
                .with_property("west", "side").unwrap(),
            10, -1, 9,
        );
        place_bb(state, level, chunk_bb, 
            block("minecraft:sticky_piston").default_state().with_property("facing", "up").unwrap(),
            9, -2, 8,
        );
        for y in [-2, -1] {
            place_bb(state, level, chunk_bb, 
                block("minecraft:sticky_piston").default_state().with_property("facing", "west").unwrap(),
                10, y, 8,
            );
        }
        place_bb(state, level, chunk_bb, 
            block("minecraft:repeater").default_state().with_property("facing", "north").unwrap(),
            10, -2, 10,
        );
        if !self.placed_hidden_chest.get() {
            let placed = create_chest(state, level, chunk_bb, random, 9, -3, 10, MAIN_CHEST);
            self.placed_hidden_chest.set(placed);
        }
    }
}

/// `StructurePiece.placeBlock` with the piece's orientation
/// (`StructurePiece`).
fn place_bb(
    state: &PieceState,
    level: &mut dyn StructureLevel,
    chunk_bb: &BoundingBox,
    st: BlockState,
    x: i32,
    y: i32,
    z: i32,
) {
    place_block_impl(state, level, st, x, y, z, chunk_bb, |_, _, _, _| true);
}

impl StructurePiece for JungleTemplePiece {
    fn state(&self) -> &PieceState {
        &self.base.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.base.state
    }

    fn live_bounding_box(&self) -> BoundingBox {
        self.live_bb.get()
    }

    /// `StructurePieceType.JUNGLE_PYRAMID_PIECE`.
    fn get_type_name(&self) -> &'static str {
        "TeJP"
    }

    /// `JungleTemplePiece.postProcess` (`JungleTemplePiece`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        if self.height_position.get() < 0 {
            let mut state = self.effective_state();
            let mut height_position = self.height_position.get();
            if !update_average_ground_height(&mut state, &mut height_position, level, chunk_bb, 0) {
                return;
            }
            self.height_position.set(height_position);
            self.live_bb.set(state.bounding_box);
        }
        self.generate(&self.effective_state(), level, chunk_bb, random);
    }
}

/// `JungleTempleStructure` (`JungleTempleStructure`).
pub struct JungleTempleStructure;

impl JungleTempleStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for JungleTempleStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:jungle_temple"
    }

    /// `JungleTempleStructure.findGenerationPoint`
    /// (`JungleTempleStructure` → `SinglePieceStructure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        single_piece_find_generation_point(
            |random, x, z| Box::new(JungleTemplePiece::new(random, x, z)),
            WIDTH,
            DEPTH,
            ctx,
            random,
            rs,
        )
    }
}
