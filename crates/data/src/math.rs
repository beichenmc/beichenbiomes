//! Basic math/geometry value types shared across crates.

/// Integer block position. Vanilla `net.minecraft.core.BlockPos`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const ZERO: BlockPos = BlockPos { x: 0, y: 0, z: 0 };

    #[inline]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        BlockPos { x, y, z }
    }
}

/// Integer chunk position. Vanilla `net.minecraft.world.level.ChunkPos`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

impl ChunkPos {
    #[inline]
    pub const fn new(x: i32, z: i32) -> Self {
        ChunkPos { x, z }
    }
}

/// Double vector. Vanilla `net.minecraft.world.phys.Vec3`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Vec3 { x, y, z }
    }
}

/// Axis-aligned bounding box. Vanilla `net.minecraft.world.phys.AABB`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min_x: f64,
    pub min_y: f64,
    pub min_z: f64,
    pub max_x: f64,
    pub max_y: f64,
    pub max_z: f64,
}

impl Aabb {
    /// The vanilla unit block AABB.
    pub const UNIT: Aabb = Aabb {
        min_x: 0.0,
        min_y: 0.0,
        min_z: 0.0,
        max_x: 1.0,
        max_y: 1.0,
        max_z: 1.0,
    };

    #[inline]
    pub const fn new(min_x: f64, min_y: f64, min_z: f64, max_x: f64, max_y: f64, max_z: f64) -> Self {
        Aabb { min_x, min_y, min_z, max_x, max_y, max_z }
    }

    /// `AABB.getSize()` (`AABB`): the
    /// average of the three side lengths (vanilla's "size", not the largest side).
    #[inline]
    pub fn size(&self) -> f64 {
        ((self.max_x - self.min_x) + (self.max_y - self.min_y) + (self.max_z - self.min_z)) / 3.0
    }

    #[inline]
    pub fn intersects(&self, other: &Aabb) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_y < other.max_y
            && self.max_y > other.min_y
            && self.min_z < other.max_z
            && self.max_z > other.min_z
    }

    /// `AABB.move(Vec3)` — returns a translated copy.
    #[inline]
    pub fn moved(&self, x: f64, y: f64, z: f64) -> Aabb {
        Aabb {
            min_x: self.min_x + x,
            min_y: self.min_y + y,
            min_z: self.min_z + z,
            max_x: self.max_x + x,
            max_y: self.max_y + y,
            max_z: self.max_z + z,
        }
    }

    /// `AABB.distanceToSqr(Vec3)` (`AABB`):
    /// the squared distance from the point to the box, 0 when the point is inside.
    /// This is the distance half of `Player.isWithinBlockInteractionRange` /
    /// `isWithinEntityInteractionRange` (`Player`), so every
    /// interaction-range gate measures against it instead of its own copy.
    #[inline]
    pub fn distance_to_sqr(&self, p: Vec3) -> f64 {
        let dx = (self.min_x - p.x).max(p.x - self.max_x).max(0.0);
        let dy = (self.min_y - p.y).max(p.y - self.max_y).max(0.0);
        let dz = (self.min_z - p.z).max(p.z - self.max_z).max(0.0);
        dx * dx + dy * dy + dz * dz
    }

    /// `new AABB(BlockPos)` (`AABB`) — the unit box of a block cell.
    #[inline]
    pub fn of_block(pos: BlockPos) -> Aabb {
        Aabb::new(
            f64::from(pos.x),
            f64::from(pos.y),
            f64::from(pos.z),
            f64::from(pos.x) + 1.0,
            f64::from(pos.y) + 1.0,
            f64::from(pos.z) + 1.0,
        )
    }
}
