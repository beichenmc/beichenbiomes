//! `BoundingBox` (309 lines):
//! integer structure bounding boxes.

use mc_data::math::{BlockPos, ChunkPos};

/// `SectionPos.blockToSectionCoord` (`SectionPos`).
const fn block_to_section_coord(block: i32) -> i32 {
    block >> 4
}

/// `BoundingBox` (`BoundingBox`). Mutable (vanilla mutates pieces in
/// place during generation), so every helper that vanilla mutates has a `mut`
/// receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BoundingBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl BoundingBox {
    /// `BoundingBox(BlockPos)` (`BoundingBox`).
    pub fn from_pos(pos: BlockPos) -> Self {
        Self::new(pos.x, pos.y, pos.z, pos.x, pos.y, pos.z)
    }

    /// `BoundingBox(int,int,int,int,int,int)` (`BoundingBox`):
    /// inverted bounds are reordered (the IDE pause is a no-op here).
    pub fn new(min_x: i32, min_y: i32, min_z: i32, max_x: i32, max_y: i32, max_z: i32) -> Self {
        if max_x < min_x || max_y < min_y || max_z < min_z {
            Self {
                min_x: min_x.min(max_x),
                min_y: min_y.min(max_y),
                min_z: min_z.min(max_z),
                max_x: min_x.max(max_x),
                max_y: min_y.max(max_y),
                max_z: min_z.max(max_z),
            }
        } else {
            Self {
                min_x,
                min_y,
                min_z,
                max_x,
                max_y,
                max_z,
            }
        }
    }

    /// `BoundingBox.fromCorners` (`BoundingBox`).
    pub fn from_corners(pos0: BlockPos, pos1: BlockPos) -> Self {
        Self::new(
            pos0.x.min(pos1.x),
            pos0.y.min(pos1.y),
            pos0.z.min(pos1.z),
            pos0.x.max(pos1.x),
            pos0.y.max(pos1.y),
            pos0.z.max(pos1.z),
        )
    }

    /// `BoundingBox.infinite` (`BoundingBox`).
    pub fn infinite() -> Self {
        Self {
            min_x: i32::MIN,
            min_y: i32::MIN,
            min_z: i32::MIN,
            max_x: i32::MAX,
            max_y: i32::MAX,
            max_z: i32::MAX,
        }
    }

    /// `BoundingBox.orientBox` (`BoundingBox`).
    #[allow(clippy::too_many_arguments)]
    pub fn orient_box(
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        off_x: i32,
        off_y: i32,
        off_z: i32,
        width: i32,
        height: i32,
        depth: i32,
        direction: crate::structure::piece::Direction,
    ) -> Self {
        use crate::structure::piece::Direction::*;
        match direction {
            North => Self::new(
                foot_x + off_x,
                foot_y + off_y,
                foot_z - depth + 1 + off_z,
                foot_x + width - 1 + off_x,
                foot_y + height - 1 + off_y,
                foot_z + off_z,
            ),
            West => Self::new(
                foot_x - depth + 1 + off_z,
                foot_y + off_y,
                foot_z + off_x,
                foot_x + off_z,
                foot_y + height - 1 + off_y,
                foot_z + width - 1 + off_x,
            ),
            East => Self::new(
                foot_x + off_z,
                foot_y + off_y,
                foot_z + off_x,
                foot_x + depth - 1 + off_z,
                foot_y + height - 1 + off_y,
                foot_z + width - 1 + off_x,
            ),
            // SOUTH and the default arm.
            _ => Self::new(
                foot_x + off_x,
                foot_y + off_y,
                foot_z + off_z,
                foot_x + width - 1 + off_x,
                foot_y + height - 1 + off_y,
                foot_z + depth - 1 + off_z,
            ),
        }
    }

    /// `BoundingBox.intersectingChunks` (`BoundingBox`).
    pub fn intersecting_chunks(&self) -> Vec<ChunkPos> {
        let min_cx = block_to_section_coord(self.min_x);
        let min_cz = block_to_section_coord(self.min_z);
        let max_cx = block_to_section_coord(self.max_x);
        let max_cz = block_to_section_coord(self.max_z);
        let mut out = Vec::new();
        for z in min_cz..=max_cz {
            for x in min_cx..=max_cx {
                out.push(ChunkPos::new(x, z));
            }
        }
        out
    }

    /// `BoundingBox.intersects(BoundingBox)` (`BoundingBox`).
    pub fn intersects(&self, other: &BoundingBox) -> bool {
        self.max_x >= other.min_x
            && self.min_x <= other.max_x
            && self.max_z >= other.min_z
            && self.min_z <= other.max_z
            && self.max_y >= other.min_y
            && self.min_y <= other.max_y
    }

    /// `BoundingBox.intersects(int,int,int,int)` (`BoundingBox`).
    pub fn intersects_xz(&self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
        self.max_x >= min_x && self.min_x <= max_x && self.max_z >= min_z && self.min_z <= max_z
    }

    /// `BoundingBox.encapsulatingBoxes` (`BoundingBox`).
    pub fn encapsulating_boxes<'a>(boxes: impl IntoIterator<Item = &'a BoundingBox>) -> Option<Self> {
        let mut it = boxes.into_iter();
        let first = it.next()?;
        let mut result = *first;
        for b in it {
            result.encapsulate(b);
        }
        Some(result)
    }

    /// `BoundingBox.encapsulate(BoundingBox)` (`BoundingBox`).
    pub fn encapsulate(&mut self, other: &BoundingBox) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.min_z = self.min_z.min(other.min_z);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
        self.max_z = self.max_z.max(other.max_z);
    }

    /// `BoundingBox.encapsulating(BoundingBox, BoundingBox)`
    /// (`BoundingBox`).
    pub fn encapsulating(a: &BoundingBox, b: &BoundingBox) -> Self {
        Self::new(
            a.min_x.min(b.min_x),
            a.min_y.min(b.min_y),
            a.min_z.min(b.min_z),
            a.max_x.max(b.max_x),
            a.max_y.max(b.max_y),
            a.max_z.max(b.max_z),
        )
    }

    /// `BoundingBox.encapsulate(BlockPos)` (`BoundingBox`).
    pub fn encapsulate_pos(&mut self, pos: BlockPos) {
        self.min_x = self.min_x.min(pos.x);
        self.min_y = self.min_y.min(pos.y);
        self.min_z = self.min_z.min(pos.z);
        self.max_x = self.max_x.max(pos.x);
        self.max_y = self.max_y.max(pos.y);
        self.max_z = self.max_z.max(pos.z);
    }

    /// `BoundingBox.move(int,int,int)` (`BoundingBox`).
    pub fn move_by(&mut self, dx: i32, dy: i32, dz: i32) {
        self.min_x += dx;
        self.min_y += dy;
        self.min_z += dz;
        self.max_x += dx;
        self.max_y += dy;
        self.max_z += dz;
    }

    /// `BoundingBox.moved` (`BoundingBox`).
    pub fn moved(&self, dx: i32, dy: i32, dz: i32) -> Self {
        Self::new(
            self.min_x + dx,
            self.min_y + dy,
            self.min_z + dz,
            self.max_x + dx,
            self.max_y + dy,
            self.max_z + dz,
        )
    }

    /// `BoundingBox.inflatedBy(int)` (`BoundingBox`).
    pub fn inflated_by(&self, amount: i32) -> Self {
        self.inflated_by_xyz(amount, amount, amount)
    }

    /// `BoundingBox.inflatedBy(int,int,int)` (`BoundingBox`).
    pub fn inflated_by_xyz(&self, x: i32, y: i32, z: i32) -> Self {
        Self::new(
            self.min_x - x,
            self.min_y - y,
            self.min_z - z,
            self.max_x + x,
            self.max_y + y,
            self.max_z + z,
        )
    }

    /// `BoundingBox.isInside(Vec3i)` / `(int,int,int)` (`BoundingBox`).
    pub fn is_inside(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && z >= self.min_z
            && z <= self.max_z
            && y >= self.min_y
            && y <= self.max_y
    }

    pub fn is_inside_pos(&self, pos: BlockPos) -> bool {
        self.is_inside(pos.x, pos.y, pos.z)
    }

    /// `BoundingBox.forAllCorners` (`BoundingBox`): the eight
    /// corners in vanilla's order (max/max/max first, min/min/min last).
    pub fn for_all_corners(&self, mut consumer: impl FnMut(BlockPos)) {
        consumer(BlockPos::new(self.max_x, self.max_y, self.max_z));
        consumer(BlockPos::new(self.min_x, self.max_y, self.max_z));
        consumer(BlockPos::new(self.max_x, self.min_y, self.max_z));
        consumer(BlockPos::new(self.min_x, self.min_y, self.max_z));
        consumer(BlockPos::new(self.max_x, self.max_y, self.min_z));
        consumer(BlockPos::new(self.min_x, self.max_y, self.min_z));
        consumer(BlockPos::new(self.max_x, self.min_y, self.min_z));
        consumer(BlockPos::new(self.min_x, self.min_y, self.min_z));
    }

    /// `BoundingBox.getLength` (`BoundingBox`).
    pub fn get_length(&self) -> (i32, i32, i32) {
        (
            self.max_x - self.min_x,
            self.max_y - self.min_y,
            self.max_z - self.min_z,
        )
    }

    /// `BoundingBox.getXSpan`/`getYSpan`/`getZSpan` (`BoundingBox`).
    pub fn x_span(&self) -> i32 {
        self.max_x - self.min_x + 1
    }

    pub fn y_span(&self) -> i32 {
        self.max_y - self.min_y + 1
    }

    pub fn z_span(&self) -> i32 {
        self.max_z - self.min_z + 1
    }

    /// `BoundingBox.getCenter` (`BoundingBox`).
    pub fn get_center(&self) -> BlockPos {
        BlockPos::new(
            self.min_x + self.x_span() / 2,
            self.min_y + self.y_span() / 2,
            self.min_z + self.z_span() / 2,
        )
    }
}
