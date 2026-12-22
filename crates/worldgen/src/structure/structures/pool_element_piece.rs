//! `PoolElementStructurePiece`
//! (164 lines): the jigsaw piece, holding a pool element, its junctions and
//! the ground-level delta the beardifier reads.

use mc_data::math::BlockPos;

use crate::structure::piece::{PieceState, Rotation, StructurePiece};
use crate::structure::pool::{JigsawJunction, LiquidSettings, PoolElementInfo, Projection, StructurePoolElement};
use crate::structure::BoundingBox;
use crate::structure::StructureLevel;

/// `PoolElementStructurePiece` (`PoolElementStructurePiece`).
///
/// Vanilla also stores the `StructureTemplateManager` the piece was built with;
/// the port resolves templates from `registry::global().templates` at
/// placement time, because every piece in this port is assembled from that
/// registry (and `StructurePiece` objects are not parameterised by a lifetime).
#[derive(Clone)]
pub struct PoolElementStructurePiece {
    pub state: PieceState,
    pub element: StructurePoolElement,
    pub position: BlockPos,
    pub rotation: Rotation,
    pub ground_level_delta: i32,
    pub junctions: Vec<JigsawJunction>,
    pub liquid_settings: LiquidSettings,
}

impl PoolElementInfo for PoolElementStructurePiece {
    fn projection(&self) -> Projection {
        self.element.get_projection()
    }

    fn ground_level_delta(&self) -> i32 {
        self.ground_level_delta
    }

    fn junctions(&self) -> &[JigsawJunction] {
        &self.junctions
    }
}

impl PoolElementStructurePiece {
    /// `PoolElementStructurePiece(StructureTemplateManager, StructurePoolElement,
    /// BlockPos, int, Rotation, BoundingBox, LiquidSettings)`
    /// (`PoolElementStructurePiece`). The `StructureTemplateManager`
    /// argument is not stored: templates are resolved from
    /// `registry::global().templates` at placement time (see the struct docs).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        element: StructurePoolElement,
        position: BlockPos,
        ground_level_delta: i32,
        rotation: Rotation,
        bounding_box: BoundingBox,
        liquid_settings: LiquidSettings,
    ) -> Self {
        // `super(StructurePieceType.JIGSAW, 0, boundingBox)`
        // (`PoolElementStructurePiece`); the piece's `rotation` field
        // is also mirrored into the shared state so `StructurePiece::get_rotation`
        // agrees (`PoolElementStructurePiece.getRotation`).
        let mut state = PieceState::new(0, bounding_box);
        state.rotation = rotation;
        Self {
            state,
            element,
            position,
            rotation,
            ground_level_delta,
            junctions: Vec::new(),
            liquid_settings,
        }
    }

    /// `PoolElementStructurePiece.addJunction` (`PoolElementStructurePiece`).
    pub fn add_junction(&mut self, junction: JigsawJunction) {
        self.junctions.push(junction);
    }

    /// `PoolElementStructurePiece.getJunctions` (`PoolElementStructurePiece`).
    pub fn get_junctions(&self) -> &[JigsawJunction] {
        &self.junctions
    }

    /// `PoolElementStructurePiece.getElement` (`PoolElementStructurePiece`).
    pub fn get_element(&self) -> &StructurePoolElement {
        &self.element
    }

    /// `PoolElementStructurePiece.getPosition` (`PoolElementStructurePiece`).
    pub fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `PoolElementStructurePiece.getGroundLevelDelta`
    /// (`PoolElementStructurePiece`).
    pub fn get_ground_level_delta(&self) -> i32 {
        self.ground_level_delta
    }

    /// `PoolElementStructurePiece.getRotation` (`PoolElementStructurePiece`).
    pub fn get_rotation(&self) -> Rotation {
        self.rotation
    }

    /// `PoolElementStructurePiece.place` (`PoolElementStructurePiece`).
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
        reference_pos: BlockPos,
        keep_jigsaws: bool,
    ) {
        // `structureManager` is the world's `StructureTemplateManager`
        // (`PoolElementStructurePiece.place` → `element.place(structureManager, …)`,
        // `PoolElementStructurePiece`); with datapack packs it is the
        // overlaid registry's (`RegistryDataLoader`).
        let data = level.worldgen_data();
        let manager = match data.as_deref() {
            Some(d) => &d.structure_registry().templates,
            None => &crate::structure::registry::global().templates,
        };
        self.element.place(
            manager,
            level,
            generator,
            self.position,
            reference_pos,
            self.rotation,
            chunk_bb,
            random,
            self.liquid_settings,
            keep_jigsaws,
        );
    }

    /// `PoolElementStructurePiece.move` (`PoolElementStructurePiece`):
    /// the bounding box and the stored position move together.
    pub fn move_piece(&mut self, dx: i32, dy: i32, dz: i32) {
        self.state.bounding_box.move_by(dx, dy, dz);
        self.position = BlockPos::new(
            self.position.x + dx,
            self.position.y + dy,
            self.position.z + dz,
        );
    }
}

impl StructurePiece for PoolElementStructurePiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    fn get_type_name(&self) -> &'static str {
        "minecraft:jigsaw"
    }

    fn as_pool_element(&self) -> Option<&dyn PoolElementInfo> {
        Some(self)
    }

    /// `PoolElementStructurePiece.move` (`PoolElementStructurePiece`).
    fn move_piece(&mut self, dx: i32, dy: i32, dz: i32) {
        PoolElementStructurePiece::move_piece(self, dx, dy, dz);
    }

    /// `PoolElementStructurePiece.getRotation` (`PoolElementStructurePiece`).
    fn get_rotation(&self) -> Rotation {
        self.rotation
    }

    /// `PoolElementStructurePiece.postProcess` (`PoolElementStructurePiece`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: mc_data::math::ChunkPos,
        reference_pos: BlockPos,
    ) {
        self.place(level, generator, random, chunk_bb, reference_pos, false);
    }
}
