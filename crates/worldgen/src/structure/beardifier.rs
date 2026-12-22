//! `Beardifier` (203 lines): the
//! terrain-adaptation kernel that `terrain_adaptation` structures (and jigsaw
//! junctions) contribute to the density `beardifier` field.
//!
//! `Beardifier.forStructuresInChunk` (`Beardifier`) collects, per
//! chunk, every rigid piece of a `terrain_adaptation != NONE` start whose
//! bounding box is within 12 blocks of the chunk, plus the jigsaw junctions of
//! `PoolElementStructurePiece`s. `Beardifier::for_references` builds it for a chunk
//! from its `structuresRefences` (`NoiseBasedChunkGenerator.createNoiseChunk`,
//! `NoiseBasedChunkGenerator`). The result is fed to
//! `density::Node::Beardifier`.

use std::sync::Arc;

use mc_data::math::ChunkPos;
use parking_lot::Mutex;

use crate::chunkgen::cache::unpack;
use crate::structure::bounding_box::BoundingBox;
use crate::structure::piece::StructurePiece;
use crate::structure::pool::{JigsawJunction, Projection};
use crate::structure::registry::StructureRegistry;
use crate::structure::{StructureStart, TerrainAdjustment};

/// `Beardifier.BEARD_KERNEL` (`Beardifier`): the 24³ lookup table.
static BEARD_KERNEL: std::sync::LazyLock<[f32; 24 * 24 * 24]> = std::sync::LazyLock::new(|| {
    let mut kernel = [0.0f32; 24 * 24 * 24];
    for zi in 0..24i32 {
        for xi in 0..24i32 {
            for yi in 0..24i32 {
                kernel[(zi * 24 * 24 + xi * 24 + yi) as usize] =
                    compute_beard_contribution_i(xi - 12, yi - 12, zi - 12) as f32;
            }
        }
    }
    kernel
});

/// `Beardifier.Rigid` (`Beardifier`).
#[derive(Clone, Copy, Debug)]
pub struct Rigid {
    pub box_: BoundingBox,
    pub terrain_adjustment: TerrainAdjustment,
    pub ground_level_delta: i32,
}

/// `Beardifier` (`Beardifier`).
#[derive(Clone, Debug)]
pub struct Beardifier {
    pub pieces: Vec<Rigid>,
    pub junctions: Vec<JigsawJunction>,
    pub affected_box: Option<BoundingBox>,
    piece_bounds: Vec<[i32; 6]>,
    tight_box: Option<BoundingBox>,
}

impl Beardifier {
    /// Constructs a [`Beardifier`] from pre-built pieces/junctions, computing
    /// `piece_bounds` and `tight_box` identically to [`BeardAccum::finish`].
    pub fn from_parts(
        pieces: Vec<Rigid>,
        junctions: Vec<JigsawJunction>,
        affected_box: Option<BoundingBox>,
    ) -> Self {
        let (piece_bounds, tight_box) = compute_tight_bounds(&pieces, &junctions);
        Self { pieces, junctions, affected_box, piece_bounds, tight_box }
    }

    /// `Beardifier.EMPTY` (`Beardifier`).
    pub fn empty() -> Self {
        Self {
            pieces: Vec::new(),
            junctions: Vec::new(),
            affected_box: None,
            piece_bounds: Vec::new(),
            tight_box: None,
        }
    }

    /// `Beardifier.forStructuresInChunk` (`Beardifier`).
    ///
    /// `starts` is the result of `StructureManager.startsForStructure(chunkPos,
    /// s -> s.terrainAdaptation() != NONE)`, i.e. the starts whose (inflated)
    /// bounding box intersects the chunk and whose terrain adaptation is not
    /// `NONE`.
    pub fn for_structures_in_chunk(
        starts: &[(TerrainAdjustment, &dyn StructurePiece)],
        chunk_pos: ChunkPos,
    ) -> Self {
        Self::for_starts_in_chunk(starts.iter().map(|(t, p)| (*t, *p)), chunk_pos)
    }

    /// Same as [`Self::for_structures_in_chunk`] over whole starts: every piece
    /// of every start is considered, exactly like vanilla's
    /// `for (StructureStart start : structureStarts) for (StructurePiece piece :
    /// start.getPieces())` loop.
    pub fn for_starts_in_chunk<'a>(
        starts: impl IntoIterator<Item = (TerrainAdjustment, &'a dyn StructurePiece)>,
        chunk_pos: ChunkPos,
    ) -> Self {
        let mut acc = BeardAccum::new(chunk_pos);
        for (terrain_adjustment, piece) in starts {
            acc.push(terrain_adjustment, piece);
        }
        acc.finish()
    }

    /// `Beardifier.forStructuresInChunk` (`Beardifier`) for a chunk's
    /// `structuresRefences`: `startsForStructure(chunkPos, s -> s.terrainAdaptation() != NONE)`
    /// (`StructureManager`, `fillStartsForStructure`) walks the references
    /// and keeps every valid start of a structure with a terrain adaptation.
    /// `start_of` resolves a referenced start by its source chunk and structure id.
    pub fn for_references(
        registry: &StructureRegistry,
        chunk_pos: ChunkPos,
        refs: &[(String, Vec<i64>)],
        start_of: impl Fn(ChunkPos, &str) -> Option<Arc<Mutex<StructureStart>>>,
    ) -> Self {
        let mut handles: Vec<(TerrainAdjustment, Arc<Mutex<StructureStart>>)> = Vec::new();
        for (structure_id, keys) in refs {
            let Some(entry) = registry.structure(structure_id) else {
                continue;
            };
            let adaptation = entry.terrain_adaptation();
            if adaptation == TerrainAdjustment::None {
                continue;
            }
            for key in keys {
                if let Some(start) = start_of(unpack(*key), structure_id) {
                    if start.lock().is_valid() {
                        handles.push((adaptation, start));
                    }
                }
            }
        }
        Self::for_handles(&handles, chunk_pos)
    }

    /// The beardifier of the starts in `handles`. Each start is locked alone, to copy out its pieces, and released
    /// before the next one is taken. A gather that held several starts at once would deadlock with another gather
    /// that takes the same two in the other order: each waits for the start the other holds.
    fn for_handles(handles: &[(TerrainAdjustment, Arc<Mutex<StructureStart>>)], chunk_pos: ChunkPos) -> Self {
        let mut acc = BeardAccum::new(chunk_pos);
        for (terrain_adjustment, start) in handles {
            let guard = start.lock();
            for piece in guard.piece_container.pieces() {
                acc.push(*terrain_adjustment, piece.as_ref());
            }
        }
        acc.finish()
    }

    /// True iff this beardifier can return a non-zero value anywhere inside the
    /// inclusive block box `[min_x..=max_x] x [min_y..=max_y] x [min_z..=max_z]`.
    #[inline]
    pub fn overlaps_box(
        &self,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) -> bool {
        let Some(tb) = self.tight_box else {
            return false;
        };
        !(max_x < tb.min_x
            || min_x > tb.max_x
            || max_y < tb.min_y
            || min_y > tb.max_y
            || max_z < tb.min_z
            || min_z > tb.max_z)
    }

    /// `Beardifier.compute` (`Beardifier`).
    #[inline]
    pub fn compute(&self, block_x: i32, block_y: i32, block_z: i32) -> f64 {
        let Some(tight_box) = self.tight_box else {
            return 0.0;
        };
        if !tight_box.is_inside(block_x, block_y, block_z) {
            return 0.0;
        }
        let kernel = &*BEARD_KERNEL;
        let mut noise_value = 0.0f32;
        for (rigid, &[ex0, ex1, ey0, ey1, ez0, ez1]) in self.pieces.iter().zip(&self.piece_bounds) {
            if block_x < ex0 || block_x > ex1 || block_z < ez0 || block_z > ez1 || block_y < ey0 || block_y > ey1 {
                continue;
            }
            let box_ = rigid.box_;
            let ground_level_delta = rigid.ground_level_delta;
            let dx = 0.max((box_.min_x - block_x).max(block_x - box_.max_x));
            let dz = 0.max((box_.min_z - block_z).max(block_z - box_.max_z));
            let ground_y = box_.min_y + ground_level_delta;
            let dy_to_ground = block_y - ground_y;
            noise_value += match rigid.terrain_adjustment {
                TerrainAdjustment::None => 0.0,
                TerrainAdjustment::Bury => get_bury_contribution(dx as f32, dy_to_ground as f32 / 2.0, dz as f32),
                TerrainAdjustment::BeardThin => {
                    get_beard_contribution_k(kernel, dx, dy_to_ground, dz, dy_to_ground) * 0.8
                }
                TerrainAdjustment::BeardBox => {
                    let dy = 0.max((ground_y - block_y).max(block_y - box_.max_y));
                    get_beard_contribution_k(kernel, dx, dy, dz, dy_to_ground) * 0.8
                }
                TerrainAdjustment::Encapsulate => {
                    let dy = 0.max((box_.min_y - block_y).max(block_y - box_.max_y));
                    get_bury_contribution(dx as f32 / 2.0, dy as f32 / 2.0, dz as f32 / 2.0) * 0.8
                }
            };
        }
        for junction in &self.junctions {
            let dx = block_x - junction.source_x;
            if !(-12..12).contains(&dx) {
                continue;
            }
            let dz = block_z - junction.source_z;
            if !(-12..12).contains(&dz) {
                continue;
            }
            let dy = block_y - junction.source_ground_y;
            if !(-12..12).contains(&dy) {
                continue;
            }
            noise_value += get_beard_contribution_unchecked(kernel, dx, dy, dz, dy) * 0.4;
        }
        noise_value as f64
    }
}

fn include_bounding_box(encompassing: Option<BoundingBox>, new_box: BoundingBox) -> BoundingBox {
    match encompassing {
        None => new_box,
        Some(b) => BoundingBox::encapsulating(&b, &new_box),
    }
}

/// `Beardifier.getBuryContribution` (`Beardifier`): float arithmetic, as vanilla.
#[inline(always)]
fn get_bury_contribution(dx: f32, dy: f32, dz: f32) -> f32 {
    let distance_sq = dx * dx + dy * dy + dz * dz;
    if distance_sq >= 36.0 {
        0.0
    } else {
        1.0 - distance_sq.sqrt() / 6.0
    }
}

#[inline(always)]
fn get_beard_contribution_unchecked(
    kernel: &[f32; 24 * 24 * 24],
    dx: i32,
    dy: i32,
    dz: i32,
    y_to_ground: i32,
) -> f32 {
    let xi = (dx + 12) as usize;
    let yi = (dy + 12) as usize;
    let zi = (dz + 12) as usize;
    let dy_with_offset = y_to_ground as f32 + 0.5;
    let dxf = dx as f32;
    let dzf = dz as f32;
    let distance_sqr = dxf * dxf + dy_with_offset * dy_with_offset + dzf * dzf;
    let value = -dy_with_offset * (fast_inv_sqrt((distance_sqr / 2.0) as f64) as f32) / 2.0;
    value * kernel[zi * 576 + xi * 24 + yi]
}

/// `Beardifier.getBeardContribution` (`Beardifier`): float arithmetic, as vanilla. `fastInvSqrt` is the
/// double-precision approximation, cast to float after the call.
#[inline(always)]
fn get_beard_contribution_k(
    kernel: &[f32; 24 * 24 * 24],
    dx: i32,
    dy: i32,
    dz: i32,
    y_to_ground: i32,
) -> f32 {
    let xi = dx + 12;
    let yi = dy + 12;
    let zi = dz + 12;
    if (xi as u32) < 24 && (yi as u32) < 24 && (zi as u32) < 24 {
        let dy_with_offset = y_to_ground as f32 + 0.5;
        let dxf = dx as f32;
        let dzf = dz as f32;
        let distance_sqr = dxf * dxf + dy_with_offset * dy_with_offset + dzf * dzf;
        let value = -dy_with_offset * (fast_inv_sqrt((distance_sqr / 2.0) as f64) as f32) / 2.0;
        value * kernel[(zi as usize) * 576 + (xi as usize) * 24 + (yi as usize)]
    } else {
        0.0
    }
}

#[allow(dead_code)]
fn get_beard_contribution(dx: i32, dy: i32, dz: i32, y_to_ground: i32) -> f32 {
    get_beard_contribution_k(&BEARD_KERNEL, dx, dy, dz, y_to_ground)
}

/// `Beardifier.computeBeardContribution(int,int,int)`
/// (`Beardifier`).
fn compute_beard_contribution_i(dx: i32, dy: i32, dz: i32) -> f64 {
    compute_beard_contribution(dx as f64, dy as f64 + 0.5, dz as f64)
}

/// `Beardifier.computeBeardContribution(int,double,int)` (`Beardifier`).
fn compute_beard_contribution(dx: f64, dy: f64, dz: f64) -> f64 {
    let distance_sqr = mth_length_squared(dx, dy, dz);
    // `Math.pow(2.718281828459045, -d / 16.0)` (`Beardifier`) —
    // `libm::pow` is the fdlibm routine Java's `StrictMath.pow` uses.
    libm::pow(2.718281828459045, -distance_sqr / 16.0)
}

/// `Mth.lengthSquared(double,double,double)` (`Mth`).
fn mth_length_squared(x: f64, y: f64, z: f64) -> f64 {
    x * x + y * y + z * z
}

/// `Mth.fastInvSqrt` (`Mth`), the 6910469410427058090 magic-constant
/// approximation. Used by `getBeardContribution`, so bit-exactness matters.
fn fast_inv_sqrt(x: f64) -> f64 {
    let xhalf = 0.5 * x;
    let i = 6910469410427058090u64.wrapping_sub((x.to_bits() as i64 >> 1) as u64);
    let x = f64::from_bits(i);
    x * (1.5 - xhalf * x * x)
}

/// Folds the pieces of a chunk's starts, in order, into the parts of a [`Beardifier`] (`Beardifier`).
struct BeardAccum {
    chunk_pos: ChunkPos,
    rigids: Vec<Rigid>,
    junctions: Vec<JigsawJunction>,
    any_piece_bb: Option<BoundingBox>,
}

impl BeardAccum {
    fn new(chunk_pos: ChunkPos) -> Self {
        Self {
            chunk_pos,
            rigids: Vec::new(),
            junctions: Vec::new(),
            any_piece_bb: None,
        }
    }

    fn include(&mut self, bb: BoundingBox) {
        self.any_piece_bb = Some(include_bounding_box(self.any_piece_bb, bb));
    }

    fn push(&mut self, terrain_adjustment: TerrainAdjustment, piece: &dyn StructurePiece) {
        let chunk_start_block_x = self.chunk_pos.x << 4;
        let chunk_start_block_z = self.chunk_pos.z << 4;
        if !piece.is_close_to_chunk(self.chunk_pos, 12) {
            return;
        }
        match piece.as_pool_element() {
            Some(pool_piece) => {
                if pool_piece.projection() == Projection::Rigid {
                    self.rigids.push(Rigid {
                        box_: *piece.get_bounding_box(),
                        terrain_adjustment,
                        ground_level_delta: pool_piece.ground_level_delta(),
                    });
                    self.include(*piece.get_bounding_box());
                }
                for junction in pool_piece.junctions() {
                    let junction_x = junction.source_x;
                    let junction_z = junction.source_z;
                    if junction_x > chunk_start_block_x - 12
                        && junction_z > chunk_start_block_z - 12
                        && junction_x < chunk_start_block_x + 15 + 12
                        && junction_z < chunk_start_block_z + 15 + 12
                    {
                        self.junctions.push(*junction);
                        self.include(BoundingBox::new(
                            junction_x,
                            junction.source_ground_y,
                            junction_z,
                            junction_x,
                            junction.source_ground_y,
                            junction_z,
                        ));
                    }
                }
            }
            None => {
                self.rigids.push(Rigid {
                    box_: *piece.get_bounding_box(),
                    terrain_adjustment,
                    ground_level_delta: 0,
                });
                self.include(*piece.get_bounding_box());
            }
        }
    }

    fn finish(self) -> Beardifier {
        let Some(any_piece_bb) = self.any_piece_bb else {
            return Beardifier::empty();
        };
        let (piece_bounds, tight_box) = compute_tight_bounds(&self.rigids, &self.junctions);
        Beardifier {
            pieces: self.rigids,
            junctions: self.junctions,
            affected_box: Some(any_piece_bb.inflated_by(24)),
            piece_bounds,
            tight_box,
        }
    }
}

fn compute_tight_bounds(
    rigids: &[Rigid],
    junctions: &[JigsawJunction],
) -> (Vec<[i32; 6]>, Option<BoundingBox>) {
    let mut tight_box: Option<BoundingBox> = None;
    let mut piece_bounds = Vec::with_capacity(rigids.len());
    for rigid in rigids {
        let b = rigid.box_;
        let gy = b.min_y + rigid.ground_level_delta;
        let bounds = match rigid.terrain_adjustment {
            TerrainAdjustment::None => [1, 0, 1, 0, 1, 0],
            TerrainAdjustment::Bury => [b.min_x - 5, b.max_x + 5, gy - 11, gy + 11, b.min_z - 5, b.max_z + 5],
            TerrainAdjustment::BeardThin => [b.min_x - 11, b.max_x + 11, gy - 12, gy + 11, b.min_z - 11, b.max_z + 11],
            TerrainAdjustment::BeardBox => [b.min_x - 11, b.max_x + 11, gy - 11, b.max_y + 11, b.min_z - 11, b.max_z + 11],
            TerrainAdjustment::Encapsulate => [b.min_x - 11, b.max_x + 11, b.min_y - 11, b.max_y + 11, b.min_z - 11, b.max_z + 11],
        };
        if bounds[0] <= bounds[1] && bounds[2] <= bounds[3] && bounds[4] <= bounds[5] {
            tight_box = Some(include_bounding_box(
                tight_box,
                BoundingBox::new(bounds[0], bounds[2], bounds[4], bounds[1], bounds[3], bounds[5]),
            ));
        }
        piece_bounds.push(bounds);
    }
    for j in junctions {
        tight_box = Some(include_bounding_box(
            tight_box,
            BoundingBox::new(
                j.source_x - 12,
                j.source_ground_y - 12,
                j.source_z - 12,
                j.source_x + 11,
                j.source_ground_y + 11,
                j.source_z + 11,
            ),
        ));
    }
    (piece_bounds, tight_box)
}

#[cfg(test)]
mod lock_order_tests {
    use super::*;
    use crate::structure::PiecesContainer;
    use std::time::Duration;

    fn start(chunk_pos: ChunkPos) -> Arc<Mutex<StructureStart>> {
        Arc::new(Mutex::new(StructureStart {
            structure: None,
            piece_container: PiecesContainer::default(),
            chunk_pos,
            references: 1,
        }))
    }

    /// A gather takes its starts one at a time. While it waits for `b`, which another thread holds, it must not
    /// hold `a`: a second gather holding `b` and waiting for `a` would deadlock with it. The pre-fix code took every
    /// guard up front, so `a` stayed locked here and this fails after the 5 s timeout.
    #[test]
    fn beardifier_holds_one_start_lock_at_a_time() {
        let a = start(ChunkPos::new(0, 0));
        let b = start(ChunkPos::new(1, 0));
        let handles = vec![(TerrainAdjustment::None, a.clone()), (TerrainAdjustment::None, b.clone())];
        let blocker = b.lock();
        let worker = std::thread::spawn(move || Beardifier::for_handles(&handles, ChunkPos::new(0, 0)));
        // Sample `a` while the worker waits for `b`. A gather that keeps `a` while it waits holds it in every
        // sample; a gather that released `a` holds it only for an instant.
        let held = (0..50)
            .filter(|_| {
                std::thread::sleep(Duration::from_millis(5));
                a.is_locked()
            })
            .count();
        drop(blocker);
        worker.join().unwrap();
        assert!(held < 25, "a gather held start a while it waited for start b ({held} of 50 samples)");
    }
}
