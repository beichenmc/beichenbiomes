//! Local port of `ScatteredFeaturePiece`
//! (103 lines) plus the `SinglePieceStructure` generation helper
//! (`SinglePieceStructure`), used by the desert pyramid, jungle
//! temple and swamp hut ports.
//!
//! The shared `structures/scattered_feature_piece.rs` /
//! `structures/single_piece_structure.rs` own the `&mut self` shape of the same
//! helpers; pieces here run their resolution from `post_process(&self)`, so
//! this module mirrors the helpers in a `&self`-compatible shape rather than
//! threading `&mut self` through the frozen trait.

use mc_data::math::BlockPos;

use crate::structure::piece::{make_bounding_box, Direction, PieceState};
use crate::structure::{BoundingBox, HeightmapType, StructureLevel};

/// `ScatteredFeaturePiece` (`ScatteredFeaturePiece`).
#[derive(Clone, Debug)]
pub struct ScatteredBase {
    pub state: PieceState,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    pub height_position: i32,
}

impl ScatteredBase {
    /// `ScatteredFeaturePiece(type, west, floor, north, width, height, depth,
    /// direction)` (`ScatteredFeaturePiece`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        west: i32,
        floor: i32,
        north: i32,
        width: i32,
        height: i32,
        depth: i32,
        direction: Direction,
    ) -> Self {
        let mut state = PieceState::new(0, make_bounding_box(west, floor, north, direction, width, height, depth));
        state.set_orientation(Some(direction));
        Self {
            state,
            width,
            height,
            depth,
            height_position: -1,
        }
    }
}

/// `ScatteredFeaturePiece.updateAverageGroundHeight`
/// (`ScatteredFeaturePiece`): average
/// `MOTION_BLOCKING_NO_LEAVES` height inside `chunk_bb`, shifting the piece's
/// bounding box by that amount plus `offset`. Returns `false` when the piece
/// has no columns inside the chunk.
pub fn update_average_ground_height(
    state: &mut PieceState,
    height_position: &mut i32,
    level: &dyn StructureLevel,
    chunk_bb: &BoundingBox,
    offset: i32,
) -> bool {
    if *height_position >= 0 {
        return true;
    }
    let mut total = 0;
    let mut count = 0;
    let bb = state.bounding_box;
    for z in bb.min_z..=bb.max_z {
        for x in bb.min_x..=bb.max_x {
            let pos = BlockPos::new(x, 64, z);
            if chunk_bb.is_inside_pos(pos) {
                total += level.height(HeightmapType::MotionBlockingNoLeaves, x, z);
                count += 1;
            }
        }
    }
    if count == 0 {
        return false;
    }
    *height_position = total / count;
    state
        .bounding_box
        .move_by(0, *height_position - state.bounding_box.min_y + offset, 0);
    true
}

/// `ScatteredFeaturePiece.updateHeightPositionToLowestGroundHeight`
/// (`ScatteredFeaturePiece`): the lowest
/// `MOTION_BLOCKING_NO_LEAVES` height over the whole bounding box.
pub fn update_height_position_to_lowest_ground_height(
    state: &mut PieceState,
    height_position: &mut i32,
    level: &dyn StructureLevel,
    offset: i32,
) -> bool {
    if *height_position >= 0 {
        return true;
    }
    let mut lowest = level.min_y() + level.height_span() + 1;
    let mut found = false;
    let bb = state.bounding_box;
    for z in bb.min_z..=bb.max_z {
        for x in bb.min_x..=bb.max_x {
            lowest = lowest.min(level.height(HeightmapType::MotionBlockingNoLeaves, x, z));
            found = true;
        }
    }
    if !found {
        return false;
    }
    *height_position = lowest;
    state
        .bounding_box
        .move_by(0, *height_position - state.bounding_box.min_y + offset, 0);
    true
}

/// `SinglePieceStructure.findGenerationPoint`
/// (`SinglePieceStructure`): `getLowestY(context, width, depth)`
/// must be at or above sea level, then the piece is placed on the chunk centre
/// at `WORLD_SURFACE_WG`.
pub fn single_piece_find_generation_point<'a>(
    construct: impl FnOnce(&mut mc_random::WorldgenRandom, i32, i32) -> Box<dyn crate::structure::StructurePiece> + 'a,
    width: i32,
    depth: i32,
    ctx: &crate::structure::GenerationContext,
    random: &'a mut mc_random::WorldgenRandom,
    rs: &'a mut crate::random_state::RandomState,
) -> Option<crate::structure::GenerationStub<'a>> {
    let min_x = ctx.chunk_pos.x << 4;
    let min_z = ctx.chunk_pos.z << 4;
    let lowest = ctx.lowest_y(min_x, min_z, width, depth, rs);
    if lowest < ctx.chunk_generator.sea_level() {
        return None;
    }
    crate::structure::on_top_of_chunk_center(ctx, HeightmapType::WorldSurfaceWg, rs, move |builder, _rs| {
        builder.add_piece(construct(random, min_x, min_z));
    })
}

/// `Mth.nextInt(random, min, max)` for a `WorldgenRandom`
/// (`Mth`): `nextInt(max - min + 1) + min`.
pub fn wrng_between(random: &mut mc_random::WorldgenRandom, min: i32, max_inclusive: i32) -> i32 {
    random.next_int_bound(max_inclusive - min + 1) + min
}

/// `feature::Rng` bridge over a `WorldgenRandom`.
///
/// Vanilla's `WorldgenRandom` *is* a `RandomSource`; in this port
/// `mc_random::WorldgenRandom` is a wrapper whose `next(bits)` delegates to
/// the inner source, and `feature::Rng` has no impl for it (only for
/// `mc_random::RandomSource`/`FeatureRng`). Structure code that gets a
/// `WorldgenRandom` (the `GenerationContext.random()` in
/// `findGenerationPoint`) needs the `Rng` surface for shared helpers such as
/// `HeightProvider::sample`, so this adapter forwards each call to
/// `WorldgenRandom`'s own ported method.
///
/// `nextGaussian` needs the `MarsagliaPolarGaussian` cache vanilla's
/// `WorldgenRandom` inherits from `LegacyRandomSource`
/// (`LegacyRandomSource`); the adapter carries one for its own
/// lifetime. Vanilla's cache would outlive the adapter (it belongs to the
/// `WorldgenRandom`), but no ported structure draws a gaussian through it —
/// the `HeightProvider` types in use sample ints/doubles only — so the
/// shorter cache lifetime is unobservable.
pub struct WrngAdapter<'a> {
    pub rng: &'a mut mc_random::WorldgenRandom,
    gaussian: crate::feature::Gaussian,
}

impl<'a> WrngAdapter<'a> {
    pub fn new(rng: &'a mut mc_random::WorldgenRandom) -> Self {
        Self {
            rng,
            gaussian: crate::feature::Gaussian::new(),
        }
    }
}

impl crate::feature::Rng for WrngAdapter<'_> {
    fn next_int(&mut self) -> i32 {
        self.rng.next_int()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.rng.next_int_bound(bound)
    }
    fn next_long(&mut self) -> i64 {
        self.rng.next_long()
    }
    /// `LegacyRandomSource.nextBoolean` = `next(1) != 0`
    /// (`LegacyRandomSource`); `WorldgenRandom.next(bits)` is the
    /// overridden entry point (`WorldgenRandom`).
    fn next_boolean(&mut self) -> bool {
        self.rng.next(1) != 0
    }
    fn next_float(&mut self) -> f32 {
        self.rng.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.rng.next_double()
    }
    /// `LegacyRandomSource.nextGaussian` (`LegacyRandomSource`):
    /// `MarsagliaPolarGaussian.nextGaussian` over `nextDouble()`
    /// (`MarsagliaPolarGaussian`).
    fn next_gaussian(&mut self) -> f64 {
        let Self { rng, gaussian } = self;
        gaussian.next(|| rng.next_double())
    }
    fn consume_count(&mut self, rounds: i32) {
        self.rng.consume_count(rounds)
    }
    /// The wrapped `WorldgenRandom`'s source (see the trait docs).
    fn as_random_source(&mut self) -> Option<&mut mc_random::RandomSource> {
        Some(self.rng.inner_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::WrngAdapter;
    use crate::feature::Rng;
    use mc_random::{RandomSource, WorldgenRandom};

    /// Piece draws take `WorldgenRandom` semantics, not the wrapped
    /// xoroshiro source's. Vanilla `WorldgenRandom extends LegacyRandomSource`
    /// (`WorldgenRandom`), so `nextInt(bound)` is `BitRandomSource`'s
    /// `next(31)` path (`BitRandomSource`), `nextBoolean` is
    /// `next(1) != 0` (`BitRandomSource`) and `nextLong` is two
    /// counted `next(32)` draws (`BitRandomSource`). Golden values
    /// were generated with the 26.2 server jar: `new WorldgenRandom(new
    /// XoroshiroRandomSource(20260930))`, then the calls below in order.
    #[test]
    fn piece_draws_follow_worldgen_random_semantics() {
        let seed = 20260930;
        let mut wr = WorldgenRandom::new(RandomSource::xoroshiro(seed));
        {
            let mut rng = WrngAdapter::new(&mut wr);
            let ints: Vec<i32> = (0..4).map(|_| rng.next_int_bound(4)).collect();
            assert_eq!(ints, [1, 0, 3, 3]);
            let bools: Vec<bool> = (0..4).map(|_| rng.next_boolean()).collect();
            assert_eq!(bools, [true, false, false, false]);
            let longs: Vec<i64> = (0..3).map(|_| rng.next_long()).collect();
            assert_eq!(
                longs,
                [-118370837977285626, 240064772509527813, -4969810821844328612]
            );
            let bounded: Vec<i32> = (0..3).map(|_| rng.next_int_bound(10)).collect();
            assert_eq!(bounded, [0, 4, 8]);
        }
        // 4 nextInt(4) + 4 nextBoolean + 3*2 nextLong + 3 nextInt(10).
        assert_eq!(wr.count, 17);
    }

    /// The same seed through the bare xoroshiro source gives different draws
    /// (`XoroshiroRandomSource.nextInt`, `XoroshiroRandomSource`,
    /// vanilla 26.2 `nextInt(4) == 2`): the regression the test above guards.
    #[test]
    fn bare_xoroshiro_draws_differ_from_piece_draws() {
        let mut xr = RandomSource::xoroshiro(20260930);
        assert_eq!(xr.next_int_bound(4), 2);
    }
}
