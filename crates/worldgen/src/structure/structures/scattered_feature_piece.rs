//! `ScatteredFeaturePiece`
//! (103 lines): the base piece for desert pyramid / jungle temple / swamp hut
//! / igloo, with the height-position helpers. Pieces embed it (`pub base:`)
//! and delegate.

use mc_data::math::BlockPos;

use crate::structure::piece::PieceState;
use crate::structure::world::HeightmapType;
use crate::structure::BoundingBox;
use crate::structure::StructureLevel;

/// `ScatteredFeaturePiece` (`ScatteredFeaturePiece`).
pub struct ScatteredFeaturePiece {
    pub state: PieceState,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    /// `heightPosition` (`ScatteredFeaturePiece`): `-1` until one of
    /// the update helpers has run.
    pub height_position: i32,
}

impl ScatteredFeaturePiece {
    /// `ScatteredFeaturePiece(StructurePieceType, int west, int floor, int north,
    /// int width, int height, int depth, Direction)`
    /// (`ScatteredFeaturePiece`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        west: i32,
        floor: i32,
        north: i32,
        width: i32,
        height: i32,
        depth: i32,
        direction: crate::structure::Direction,
    ) -> Self {
        // `super(type, 0, StructurePiece.makeBoundingBox(...))` + `setOrientation`
        // (`ScatteredFeaturePiece`).
        let bounding_box =
            crate::structure::piece::make_bounding_box(west, floor, north, direction, width, height, depth);
        Self {
            state: PieceState::new(0, bounding_box).with_orientation(Some(direction)),
            width,
            height,
            depth,
            height_position: -1,
        }
    }

    /// `ScatteredFeaturePiece.addAdditionalSaveData`
    /// (`ScatteredFeaturePiece`).
    pub fn save_extra(&self, tag: &mut mc_nbt::Compound) {
        tag.insert("Width", mc_nbt::Tag::Int(self.width));
        tag.insert("Height", mc_nbt::Tag::Int(self.height));
        tag.insert("Depth", mc_nbt::Tag::Int(self.depth));
        tag.insert("HPos", mc_nbt::Tag::Int(self.height_position));
    }

    /// `ScatteredFeaturePiece.updateAverageGroundHeight`
    /// (`ScatteredFeaturePiece`): the mean
    /// `MOTION_BLOCKING_NO_LEAVES` height over the piece footprint inside the
    /// chunk box.
    pub fn update_average_ground_height(
        &mut self,
        level: &dyn StructureLevel,
        chunk_bb: &BoundingBox,
        offset: i32,
    ) -> bool {
        if self.height_position >= 0 {
            return true;
        }
        let bb = self.state.bounding_box;
        let mut total = 0i64;
        let mut count = 0i64;
        for z in bb.min_z..=bb.max_z {
            for x in bb.min_x..=bb.max_x {
                let pos = BlockPos::new(x, 64, z);
                if chunk_bb.is_inside_pos(pos) {
                    total += level.height(HeightmapType::MotionBlockingNoLeaves, x, z) as i64;
                    count += 1;
                }
            }
        }
        if count == 0 {
            return false;
        }
        self.height_position = (total / count) as i32;
        self.state.bounding_box.move_by(
            0,
            self.height_position - self.state.bounding_box.min_y + offset,
            0,
        );
        true
    }

    /// `ScatteredFeaturePiece.updateHeightPositionToLowestGroundHeight`
    /// (`ScatteredFeaturePiece`): the minimum
    /// `MOTION_BLOCKING_NO_LEAVES` height over the piece footprint.
    pub fn update_height_position_to_lowest_ground_height(
        &mut self,
        level: &dyn StructureLevel,
        offset: i32,
    ) -> bool {
        if self.height_position >= 0 {
            return true;
        }
        // `int lowestGroundHeight = level.getMaxY() + 1;`
        let mut lowest_ground_height = level.min_y() + level.height_span();
        let mut found_position_within_bounding_box = false;
        let bb = self.state.bounding_box;
        for z in bb.min_z..=bb.max_z {
            for x in bb.min_x..=bb.max_x {
                lowest_ground_height = lowest_ground_height.min(level.height(
                    HeightmapType::MotionBlockingNoLeaves,
                    x,
                    z,
                ));
                found_position_within_bounding_box = true;
            }
        }
        if !found_position_within_bounding_box {
            return false;
        }
        self.height_position = lowest_ground_height;
        self.state.bounding_box.move_by(
            0,
            self.height_position - self.state.bounding_box.min_y + offset,
            0,
        );
        true
    }
}
