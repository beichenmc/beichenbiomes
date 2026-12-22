//! `SwampHutStructure`
//! (30 lines) and `SwampHutPiece` (130 lines): a scattered-feature hut
//! that spawns a witch and a cat.

use std::cell::Cell;

use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use mc_nbt::{Compound, Tag};
use serde_json::Value;
use crate::structure::finalize_spawn::{finalize_structure_entity, finalize_structure_entity_in};

use crate::random_state::RandomState;
use crate::structure::piece::{Direction, PieceState, StructurePiece};
use crate::structure::structures::igloo::shared_scattered::{update_average_ground_height, ScatteredBase};
use crate::structure::{
    on_top_of_chunk_center, BoundingBox, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel,
};

/// `SwampHutPiece` (`SwampHutPiece`).
pub struct SwampHutPiece {
    pub base: ScatteredBase,
    /// `heightPosition` resolved on the first post-process pass.
    pub height_position: Cell<i32>,
    /// The piece's live bounding box after the ground-height shift.
    pub live_bb: Cell<BoundingBox>,
    /// `spawnedWitch` (`SwampHutPiece`); persistent across chunk
    /// `postProcess` calls.
    pub spawned_witch: Cell<bool>,
    /// `spawnedCat` (`SwampHutPiece`).
    pub spawned_cat: Cell<bool>,
}

impl SwampHutPiece {
    /// The piece state with the ground-height-shifted bounding box applied.
    fn effective_state(&self) -> PieceState {
        let mut state = self.base.state.clone();
        state.bounding_box = self.live_bb.get();
        state
    }

    /// `SwampHutPiece(RandomSource, int west, int north)`
    /// (`SwampHutPiece`): 7x7x9 at floor 64.
    pub fn new(random: &mut WorldgenRandom, west: i32, north: i32) -> Self {
        let direction = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
        let base = ScatteredBase::new(west, 64, north, 7, 7, 9, direction);
        Self {
            live_bb: Cell::new(base.state.bounding_box),
            base,
            height_position: Cell::new(-1),
            spawned_witch: Cell::new(false),
            spawned_cat: Cell::new(false),
        }
    }

    /// `SwampHutPiece.postProcess` (`SwampHutPiece`).
    fn generate(&self, state: &PieceState, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox) {
        let planks = block("minecraft:spruce_planks").default_state();
        let air = BlockState::AIR;
        let log = block("minecraft:oak_log").default_state();
        let fence = block("minecraft:oak_fence").default_state();
        // `SwampHutPiece`.
        crate::structure::piece::generate_box(state, level, chunk_bb, 1, 1, 1, 5, 1, 7, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 1, 4, 2, 5, 4, 7, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 2, 1, 0, 4, 1, 0, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 2, 2, 2, 3, 3, 2, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 1, 2, 3, 1, 3, 6, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 5, 2, 3, 5, 3, 6, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 2, 2, 7, 4, 3, 7, planks, planks, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 1, 0, 2, 1, 3, 2, log, log, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 5, 0, 2, 5, 3, 2, log, log, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 1, 0, 7, 1, 3, 7, log, log, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 5, 0, 7, 5, 3, 7, log, log, false);
        place_bb(state, level, chunk_bb, fence, 2, 3, 2);
        place_bb(state, level, chunk_bb, fence, 3, 3, 7);
        place_bb(state, level, chunk_bb, air, 1, 3, 4);
        place_bb(state, level, chunk_bb, air, 5, 3, 4);
        place_bb(state, level, chunk_bb, air, 5, 3, 5);
        place_bb(state, level, chunk_bb, block("minecraft:potted_red_mushroom").default_state(), 1, 3, 5);
        place_bb(state, level, chunk_bb, block("minecraft:crafting_table").default_state(), 3, 2, 6);
        place_bb(state, level, chunk_bb, block("minecraft:cauldron").default_state(), 4, 2, 6);
        place_bb(state, level, chunk_bb, fence, 1, 2, 1);
        place_bb(state, level, chunk_bb, fence, 5, 2, 1);

        // `SwampHutPiece`: spruce stairs around the roof edge.
        let stairs = block("minecraft:spruce_stairs").default_state();
        let north_stairs = stairs.with_property("facing", "north").unwrap();
        let east_stairs = stairs.with_property("facing", "east").unwrap();
        let west_stairs = stairs.with_property("facing", "west").unwrap();
        let south_stairs = stairs.with_property("facing", "south").unwrap();
        crate::structure::piece::generate_box(state, level, chunk_bb, 0, 4, 1, 6, 4, 1, north_stairs, north_stairs, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 0, 4, 2, 0, 4, 7, east_stairs, east_stairs, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 6, 4, 2, 6, 4, 7, west_stairs, west_stairs, false);
        crate::structure::piece::generate_box(state, level, chunk_bb, 0, 4, 8, 6, 4, 8, south_stairs, south_stairs, false);
        place_bb(state, level, chunk_bb, north_stairs.with_property("shape", "outer_right").unwrap(), 0, 4, 1);
        place_bb(state, level, chunk_bb, north_stairs.with_property("shape", "outer_left").unwrap(), 6, 4, 1);
        place_bb(state, level, chunk_bb, south_stairs.with_property("shape", "outer_left").unwrap(), 0, 4, 8);
        place_bb(state, level, chunk_bb, south_stairs.with_property("shape", "outer_right").unwrap(), 6, 4, 8);

        // `SwampHutPiece`: support columns.
        for z in (2..=7).step_by(5) {
            for x in (1..=5).step_by(4) {
                crate::structure::piece::fill_column_down(state, level, log, x, -1, z, chunk_bb);
            }
        }

        // `SwampHutPiece`: witch spawn — `create`, `setPersistenceRequired`, `snapTo`, then
        // `finalizeSpawn(level, difficulty, STRUCTURE, null)` before `addFreshEntityWithPassengers`.
        if !self.spawned_witch.get() {
            let pos = crate::structure::piece::piece_world_pos(state, 2, 2, 5);
            if chunk_bb.is_inside_pos(pos) {
                self.spawned_witch.set(true);
                let mut nbt = Compound::new();
                // `setPersistenceRequired` (`SwampHutPiece`).
                nbt.insert("PersistenceRequired", Tag::Byte(1));
                let finalized = finalize_structure_entity(level, "minecraft:witch", pos, nbt);
                finalized.add_to(level, "minecraft:witch", pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
            }
        }
        self.spawn_cat(state, level, chunk_bb);
    }

    /// `SwampHutPiece.spawnCat` (`SwampHutPiece`): the same sequence with a cat. `Cat.finalizeSpawn`
    /// (`Cat`) selects the `all_black` variant here: its priority-1 `StructureCheck` on
    /// `#minecraft:cats_spawn_as_black` finds this very piece (`CatVariants`).
    fn spawn_cat(&self, state: &PieceState, level: &mut dyn StructureLevel, chunk_bb: &BoundingBox) {
        if !self.spawned_cat.get() {
            let pos = crate::structure::piece::piece_world_pos(state, 2, 2, 5);
            if chunk_bb.is_inside_pos(pos) {
                self.spawned_cat.set(true);
                let mut nbt = Compound::new();
                nbt.insert("PersistenceRequired", Tag::Byte(1));
                let finalized = finalize_structure_entity_in(level, "minecraft:cat", pos, nbt, Some(true));
                finalized.add_to(level, "minecraft:cat", pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
            }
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
    crate::structure::piece::place_block_impl(state, level, st, x, y, z, chunk_bb, |_, _, _, _| true);
}

impl StructurePiece for SwampHutPiece {
    fn state(&self) -> &PieceState {
        &self.base.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.base.state
    }

    fn live_bounding_box(&self) -> BoundingBox {
        self.live_bb.get()
    }

    /// `StructurePieceType.SWAMPLAND_HUT`.
    fn get_type_name(&self) -> &'static str {
        "TeSH"
    }

    /// `SwampHutPiece.postProcess` (`SwampHutPiece`): heights first.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        _random: &mut WorldgenRandom,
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
        self.generate(&self.effective_state(), level, chunk_bb);
    }
}

/// `SwampHutStructure` (`SwampHutStructure`).
pub struct SwampHutStructure;

impl SwampHutStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for SwampHutStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:swamp_hut"
    }

    /// `SwampHutStructure.findGenerationPoint`
    /// (`SwampHutStructure`): `onTopOfChunkCenter(WORLD_SURFACE_WG)`
    /// then a `SwampHutPiece` at the chunk's min corner.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        on_top_of_chunk_center(ctx, HeightmapType::WorldSurfaceWg, rs, move |builder, _rs| {
            builder.add_piece(Box::new(SwampHutPiece::new(
                random,
                ctx.chunk_pos.x << 4,
                ctx.chunk_pos.z << 4,
            )));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::test_support::TestLevel;
    use mc_random::RandomSource;

    /// `Mob.finalizeSpawn`'s draws (`Mob`): two doubles, one float.
    fn mob_tail(r: &mut RandomSource) {
        r.next_double();
        r.next_double();
        r.next_float();
    }

    /// `SwampHutPiece.postProcess` (`SwampHutPiece`): the witch and the cat are finalized with the
    /// STRUCTURE reason. `Raider.finalizeSpawn` makes the witch raid-eligible (`Raider`); `Cat.finalizeSpawn`
    /// picks `all_black` inside a swamp hut (`CatVariants`, priority 1) and a sound variant
    /// (`Cat`). Each runs `Mob.finalizeSpawn` first.
    #[test]
    fn the_hut_witch_can_join_raids_and_the_hut_cat_is_all_black() {
        let mut rng = WorldgenRandom::new(RandomSource::create(5));
        let piece = SwampHutPiece::new(&mut rng, 0, 0);
        let mut level = TestLevel::new(77);
        piece.generate(&piece.effective_state(), &mut level, &BoundingBox::infinite());

        let witch = level.entities.iter().find(|e| e.0 == "minecraft:witch").expect("witch");
        let witch_tag = witch.4.as_ref().expect("witch nbt");
        assert_eq!(witch_tag.get_bool("CanJoinRaid"), Some(true), "a STRUCTURE witch may join raids");
        let cat = level.entities.iter().find(|e| e.0 == "minecraft:cat").expect("cat");
        let cat_tag = cat.4.as_ref().expect("cat nbt");
        assert_eq!(cat_tag.get_str("variant"), Some("minecraft:all_black"));
        assert!(cat_tag.get_str("sound_variant").is_some(), "Cat.finalizeSpawn picks a sound variant");

        // Region stream: witch tail, then cat tail, variant `nextInt(1)` and sound `nextInt(n)`.
        let mut reference = RandomSource::create(77);
        mob_tail(&mut reference);
        mob_tail(&mut reference);
        reference.next_int_bound(1);
        let sounds = mc_data::synced::REGISTRIES
            .iter()
            .find(|(name, _)| *name == "minecraft:cat_sound_variant")
            .map(|(_, e)| e.len() as i32)
            .unwrap();
        reference.next_int_bound(sounds);
        assert_eq!(level.random.next_int(), reference.next_int(), "the hut consumes both finalize chains");
    }
}
