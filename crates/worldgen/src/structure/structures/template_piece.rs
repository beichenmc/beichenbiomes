//! `TemplateStructurePiece`
//! (145 lines): the base for pieces that place a structure template with
//! `StructurePlaceSettings` (ocean ruins, shipwrecks, igloos, ruined portals,
//! trail ruins' ...). Pieces embed it and delegate, like
//! `ScatteredFeaturePiece`.
//!
//! Vanilla's `handleDataMarker` is an abstract subclass hook; the port models
//! it as [`DataMarkerHandler`], which the concrete piece passes to
//! [`TemplateStructurePiece::post_process_template`].
//!
//! The scaffold's `offsetToPosition`/`offsetToBlockPosition` helpers do not
//! exist in 26.1.2 (`TemplateStructurePiece` has `handleDataMarker` and
//! `move` at those line numbers) and were removed.

use std::sync::Arc;

use mc_data::block::Block;
use mc_data::math::BlockPos;

use crate::structure::piece::PieceState;
use crate::structure::template::{
    StructurePlaceSettings, StructureTemplate,
};
use crate::structure::{BoundingBox, StructureLevel};

/// `Blocks.STRUCTURE_BLOCK`/`Blocks.JIGSAW` for the per-piece marker filters —
/// resolved once (they ran a registry binary search per placed piece).
static STRUCTURE_BLOCK: std::sync::LazyLock<Block> =
    std::sync::LazyLock::new(|| Block::from_name("minecraft:structure_block").expect("structure block"));
static JIGSAW_BLOCK: std::sync::LazyLock<Block> =
    std::sync::LazyLock::new(|| Block::from_name("minecraft:jigsaw").expect("jigsaw block"));

/// `TemplateStructurePiece.handleDataMarker`
/// (`TemplateStructurePiece`): the subclass hook invoked for every
/// `StructureMode.DATA` marker block of the placed template.
pub trait DataMarkerHandler {
    fn handle_data_marker(
        &self,
        marker_id: &str,
        position: BlockPos,
        level: &mut dyn StructureLevel,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
    );
}

/// `TemplateStructurePiece` (`TemplateStructurePiece`).
pub struct TemplateStructurePiece {
    pub state: PieceState,
    /// `templateName` (`TemplateStructurePiece`): the template id.
    pub template_name: String,
    /// `template` (`TemplateStructurePiece`).
    pub template: Arc<StructureTemplate>,
    /// `templatePosition` (`TemplateStructurePiece`).
    pub template_position: BlockPos,
    /// `placeSettings` (`TemplateStructurePiece`).
    pub place_settings: StructurePlaceSettings,
}

impl TemplateStructurePiece {
    /// `TemplateStructurePiece(StructurePieceType, int, StructureTemplateManager,
    /// Identifier, String, StructurePlaceSettings, BlockPos)`
    /// (`TemplateStructurePiece`) with the bounding box precomputed
    /// by the caller from `StructureTemplate::get_bounding_box`.
    pub fn new(
        gen_depth: i32,
        template: Arc<StructureTemplate>,
        template_position: BlockPos,
        place_settings: StructurePlaceSettings,
        bounding_box: BoundingBox,
    ) -> Self {
        // `setOrientation(Direction.NORTH)` (`TemplateStructurePiece`).
        let mut state = PieceState::new(gen_depth, bounding_box)
            .with_orientation(Some(crate::structure::Direction::North));
        // The template's own rotation lives in `place_settings`
        // (`getRotation`, `TemplateStructurePiece`).
        state.rotation = place_settings.rotation;
        Self {
            state,
            template_name: template.id.clone(),
            template,
            template_position,
            place_settings,
        }
    }

    /// `TemplateStructurePiece.makeTemplateLocation`
    /// (`TemplateStructurePiece`).
    pub fn make_template_location(&self) -> &str {
        &self.template_name
    }

    /// `TemplateStructurePiece.postProcess` (`TemplateStructurePiece`).
    ///
    /// Sets the chunk bounding box, recomputes the piece's bounding box from
    /// the template, places it (update flags `2`), then invokes `handler` for
    /// every `DATA` structure block and replaces jigsaw blocks with their
    /// `final_state`. Returns `false` when the template did not place
    /// (`StructureTemplate.placeInWorld` returned false), like vanilla's
    /// skipped marker loops.
    pub fn post_process_template(
        &self,
        handler: &dyn DataMarkerHandler,
        level: &mut dyn StructureLevel,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
        reference_pos: BlockPos,
    ) -> bool {
        // `placeSettings.setBoundingBox(chunkBB)` + `boundingBox = template.getBoundingBox(...)`
        // (`TemplateStructurePiece`).
        let mut settings = self.place_settings.clone();
        settings.bounding_box = Some(*chunk_bb);
        let _recomputed = self
            .template
            .get_bounding_box(self.template_position, &settings);
        let placed = {
            let mut wrng = crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
            self.template.place_in_world(
                level,
                self.template_position,
                reference_pos,
                &mut settings,
                &mut wrng,
                2,
            )
        };
        if !placed {
            return false;
        }

        // `StructureMode.DATA` markers (`TemplateStructurePiece`).
        for data_marker in self.template.filter_blocks(
            self.template_position,
            &mut settings,
            *STRUCTURE_BLOCK,
            true,
        ) {
            let Some(nbt) = data_marker.nbt.as_deref() else {
                continue;
            };
            // `nbt.<StructureMode>read("mode", StructureMode.LEGACY_CODEC)`
            // (`TemplateStructurePiece`): the case-sensitive enum name
            // (`ExtraCodecs.legacyEnum`, `ExtraCodecs`), stored
            // upper-case (`"DATA"`) in the templates.
            let Some(mode) = nbt.get_str("mode") else {
                continue;
            };
            if mode == "DATA" {
                handler.handle_data_marker(
                    nbt.get_str("metadata").unwrap_or(""),
                    data_marker.pos,
                    level,
                    random,
                    chunk_bb,
                );
            }
        }

        // `final_state` replacement (`TemplateStructurePiece`).
        for jigsaw_block in self.template.filter_blocks(
            self.template_position,
            &mut settings,
            *JIGSAW_BLOCK,
            true,
        ) {
            let Some(nbt) = jigsaw_block.nbt.as_deref() else {
                continue;
            };
            let state_string = nbt.get_str("final_state").unwrap_or("minecraft:air");
            // `BlockStateParser.parseForBlock(...).blockState()`
            // (`TemplateStructurePiece`); an unparsable state is logged
            // and the jigsaw becomes `Blocks.AIR.defaultBlockState()`, the
            // `targetState` the vanilla catch block leaves in place.
            let target_state = crate::structure::processor::parse_block_state_str(state_string)
                .unwrap_or_else(|| {
                    tracing::error!(
                        "Error while parsing blockstate {state_string} in jigsaw block @ {:?}",
                        jigsaw_block.pos
                    );
                    mc_data::block::BlockState::AIR
                });
            level.set_block_state(jigsaw_block.pos, target_state);
        }
        true
    }

    /// `TemplateStructurePiece.move` (`TemplateStructurePiece`):
    /// the template position moves with the box.
    pub fn move_piece(&mut self, dx: i32, dy: i32, dz: i32) {
        self.state.bounding_box.move_by(dx, dy, dz);
        self.template_position = BlockPos::new(
            self.template_position.x + dx,
            self.template_position.y + dy,
            self.template_position.z + dz,
        );
    }

    /// `TemplateStructurePiece.getRotation` (`TemplateStructurePiece`).
    pub fn get_rotation(&self) -> crate::structure::piece::Rotation {
        self.place_settings.rotation
    }
}
