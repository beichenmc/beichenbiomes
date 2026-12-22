//! `BuriedTreasureStructure`
//! (32 lines) and `BuriedTreasurePieces` (84 lines): a single-block piece
//! buried under the ocean floor that places a treasure chest plus a small
//! sphere of sand/gravel around it.

use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{create_chest_at, Direction, PieceState, StructurePiece};
use crate::structure::{
    on_top_of_chunk_center, BoundingBox, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel,
};

/// `BuiltInLootTables.BURIED_TREASURE`.
const LOOT_TABLE: &str = "minecraft:chests/buried_treasure";

/// `BuriedTreasurePieces.BuriedTreasurePiece` (`BuriedTreasurePieces`).
pub struct BuriedTreasurePiece {
    pub state: PieceState,
}

impl BuriedTreasurePiece {
    /// `BuriedTreasurePiece(BlockPos offset)` (`BuriedTreasurePieces`):
    /// a single-block bounding box at the given offset.
    pub fn new(offset: BlockPos) -> Self {
        Self {
            state: PieceState::new(0, BoundingBox::from_pos(offset)),
        }
    }
}

impl StructurePiece for BuriedTreasurePiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.BURIED_TREASURE_PIECE`.
    fn get_type_name(&self) -> &'static str {
        "BTP"
    }

    /// `BuriedTreasurePieces.BuriedTreasurePiece.postProcess`
    /// (`BuriedTreasurePieces`): walk down from the ocean floor to
    /// the first hard rock, then shell the treasure in with sand.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _reference_pos: BlockPos,
    ) {
        let sandstone = block("minecraft:sandstone");
        let stone = block("minecraft:stone");
        let andesite = block("minecraft:andesite");
        let granite = block("minecraft:granite");
        let diorite = block("minecraft:diorite");
        let sand = block("minecraft:sand");

        let mut y = level.height(
            HeightmapType::OceanFloorWg,
            self.state.bounding_box.min_x,
            self.state.bounding_box.min_z,
        );
        while y > level.min_y() {
            let pos = BlockPos::new(self.state.bounding_box.min_x, y, self.state.bounding_box.min_z);
            let current_state = level.block_state(pos);
            let below_state = level.block_state(BlockPos::new(pos.x, y - 1, pos.z));
            if [sandstone, stone, andesite, granite, diorite].contains(&below_state.block()) {
                let soft_state = if !current_state.is_air() && !Self::is_liquid(current_state) {
                    current_state
                } else {
                    sand.default_state()
                };
                for direction in Direction::VALUES {
                    let (dx, dy, dz) = direction.step();
                    let relative_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                    let relative_state = level.block_state(relative_pos);
                    if relative_state.is_air() || Self::is_liquid(relative_state) {
                        let below_relative =
                            BlockPos::new(relative_pos.x, relative_pos.y - 1, relative_pos.z);
                        let below_relative_state = level.block_state(below_relative);
                        if (below_relative_state.is_air() || Self::is_liquid(below_relative_state))
                            && direction != Direction::Up
                        {
                            level.set_block_state(relative_pos, below_state);
                        } else {
                            level.set_block_state(relative_pos, soft_state);
                        }
                    }
                }
                // `this.boundingBox = new BoundingBox(pos)` (`BuriedTreasurePieces`):
                // the piece's tracked bounding box moves to the found spot; the
                // trait cannot mutate `state` from `&self`, so the chest position
                // is passed directly (observationally identical for placement).
                create_chest_at(&self.state, level, chunk_bb, random, pos, LOOT_TABLE, None);
                return;
            }
            y -= 1;
        }
    }
}

impl BuriedTreasurePiece {
    /// `isLiquid` (`BuriedTreasurePieces`).
    fn is_liquid(state: BlockState) -> bool {
        let b = state.block();
        b == block("minecraft:water") || b == block("minecraft:lava")
    }
}

/// `BuriedTreasureStructure` (`BuriedTreasureStructure`).
pub struct BuriedTreasureStructure;

impl BuriedTreasureStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for BuriedTreasureStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:buried_treasure"
    }

    /// `BuriedTreasureStructure.findGenerationPoint`
    /// (`BuriedTreasureStructure`): `onTopOfChunkCenter(OCEAN_FLOOR_WG)`
    /// and a `BuriedTreasurePiece` at `(blockX(9), 90, blockZ(9))`.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        _random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        on_top_of_chunk_center(ctx, HeightmapType::OceanFloorWg, rs, move |builder, _rs| {
            let offset = BlockPos::new(
                (ctx.chunk_pos.x << 4) + 9,
                90,
                (ctx.chunk_pos.z << 4) + 9,
            );
            builder.add_piece(Box::new(BuriedTreasurePiece::new(offset)));
        })
    }
}
