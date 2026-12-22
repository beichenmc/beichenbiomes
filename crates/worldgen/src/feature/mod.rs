//! `world/level/levelgen/feature/**`, `world/level/levelgen/placement/**`,
//! `world/level/levelgen/blockpredicates/**`,
//! `world/level/levelgen/heightproviders/**` and `util/valueproviders/**`
//! ports — the `ChunkStatus.FEATURES` (biome decoration) stage.
//!
//! Vanilla split (all under `vanilla-reference`):
//! * `feature/Feature` — one `Feature` subclass per `configured_feature`
//!   `type`; `Feature.place(FeaturePlaceContext)` is the entry point.
//! * `placement/* Java` — `PlacementModifier`s filter/scatter the origin
//!   before a `ConfiguredFeature` is placed, `PlacedFeature.placeWithContext`.
//! * `world/level/biome/FeatureSorter` +
//!   `world/level/chunk/ChunkGenerator.applyBiomeDecoration` — the per-chunk
//!   decoration loop.
//! * `server/level/WorldGenRegion` — the 3×3 chunk write region features
//!   see (`FeatureLevel` here).
//!
//! This module owns every type the features touch; `region.rs` provides the
//! proto-chunk backed `FeatureLevel` (`FeatureRegion`) and `registry.rs` the
//! data-driven `configured_feature` / `placed_feature` registry.

pub mod blocks;
pub mod climate;
pub mod config;
pub mod decoration;
pub mod fossil;
pub mod placement;
pub mod predicates;
pub mod providers;
pub mod region;
pub mod registry;
pub mod rule_test;
pub mod sorter;
pub mod states;
pub mod trace;
pub mod validate;
// Feature families (one module per `Feature` subclass group).
pub mod crevasse;
pub mod disk;
pub mod dripstone;
pub mod end;
pub mod geode;
pub mod lake;
pub mod misc;
pub mod mushrooms;
pub mod nether;
pub mod ore;
pub mod patch;
pub mod spring;
pub mod template;
pub mod tree;
pub mod vegetation;
pub mod water;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_random::{RandomSource, WorldgenRandom};
use std::panic::Location;

/// Registry index meaning "not a registry entry" — used for `ConfiguredRef` /
/// `PlacedRef` inlined in a config (`RegistryFileCodec` accepts an inline
/// object as well as a registry id).
pub const INLINE: u32 = u32::MAX;

// ---------------------------------------------------------------------------
// `BlockPos` helpers (`BlockPos` / `Vec3i`)
// ---------------------------------------------------------------------------

/// `Vec3i`/`BlockPos` methods the features use (`Vec3i`).
pub trait PosExt: Copy {
    fn offset(self, dx: i32, dy: i32, dz: i32) -> Self;
    /// `Vec3i.above(int)` (`Vec3i`).
    fn above(self, n: i32) -> Self;
    /// `Vec3i.below(int)`.
    fn below(self, n: i32) -> Self;
    /// `Vec3i.north(int)`.
    fn north(self, n: i32) -> Self;
    /// `Vec3i.south(int)`.
    fn south(self, n: i32) -> Self;
    /// `Vec3i.west(int)`.
    fn west(self, n: i32) -> Self;
    /// `Vec3i.east(int)`.
    fn east(self, n: i32) -> Self;
    fn at_y(self, y: i32) -> Self;
    /// `Vec3i.relative(Direction)`.
    fn relative(self, dir: Direction) -> Self;
    /// `Vec3i.relative_n(Direction, int)`.
    fn relative_n(self, dir: Direction, n: i32) -> Self;
}

impl PosExt for BlockPos {
    #[inline]
    fn offset(self, dx: i32, dy: i32, dz: i32) -> Self {
        BlockPos::new(
            self.x.wrapping_add(dx),
            self.y.wrapping_add(dy),
            self.z.wrapping_add(dz),
        )
    }
    #[inline]
    fn above(self, n: i32) -> Self {
        self.offset(0, n, 0)
    }
    #[inline]
    fn below(self, n: i32) -> Self {
        self.offset(0, -n, 0)
    }
    #[inline]
    fn north(self, n: i32) -> Self {
        self.offset(0, 0, -n)
    }
    #[inline]
    fn south(self, n: i32) -> Self {
        self.offset(0, 0, n)
    }
    #[inline]
    fn west(self, n: i32) -> Self {
        self.offset(-n, 0, 0)
    }
    #[inline]
    fn east(self, n: i32) -> Self {
        self.offset(n, 0, 0)
    }
    #[inline]
    fn at_y(self, y: i32) -> Self {
        BlockPos::new(self.x, y, self.z)
    }
    #[inline]
    fn relative(self, dir: Direction) -> Self {
        let (dx, dy, dz) = dir.step();
        self.offset(dx, dy, dz)
    }
    #[inline]
    fn relative_n(self, dir: Direction, n: i32) -> Self {
        let (dx, dy, dz) = dir.step();
        self.offset(dx * n, dy * n, dz * n)
    }
}

// ---------------------------------------------------------------------------
// `Direction` / `Axis`
// ---------------------------------------------------------------------------

/// `net.minecraft.core.Direction` (`Direction`). Field order is the
/// vanilla ordinal order — observable wherever `Direction.values()` is walked
/// (`Feature.checkNeighbors`, `Direction.Plane`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    Down,
    Up,
    North,
    South,
    West,
    East,
}

impl Direction {
    /// `Direction.values()` (`Direction`).
    pub const VALUES: [Direction; 6] = [
        Direction::Down,
        Direction::Up,
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
    ];

    /// `Direction.Plane.HORIZONTAL.faces` (`Direction`) —
    /// `[NORTH, EAST, SOUTH, WEST]`, not the ordinal order.
    pub const PLANE_HORIZONTAL: [Direction; 4] = [
        Direction::North,
        Direction::East,
        Direction::South,
        Direction::West,
    ];

    /// `Direction.Plane.VERTICAL.faces` (`Direction`).
    pub const PLANE_VERTICAL: [Direction; 2] = [Direction::Up, Direction::Down];

    /// `Direction.Plane.HORIZONTAL.axis` (`Direction`).
    pub const HORIZONTAL_AXES: [Axis; 2] = [Axis::X, Axis::Z];

    /// `Direction.Plane.getRandomDirection` (`Direction`) =
    /// `Util.getRandom(faces, random)`.
    pub fn get_random_horizontal(random: &mut dyn Rng) -> Direction {
        Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize]
    }

    /// `Direction.getRandom` (`Direction`) = `Util.getRandom(VALUES, random)`.
    pub fn get_random_maybe_vertical(random: &mut dyn Rng) -> Direction {
        Direction::VALUES[random.next_int_bound(6) as usize]
    }

    /// `Direction.getStepX/Y/Z` (`Direction`).
    #[inline]
    pub const fn step(self) -> (i32, i32, i32) {
        match self {
            Direction::Down => (0, -1, 0),
            Direction::Up => (0, 1, 0),
            Direction::North => (0, 0, -1),
            Direction::South => (0, 0, 1),
            Direction::West => (-1, 0, 0),
            Direction::East => (1, 0, 0),
        }
    }

    /// `Direction.getOpposite` (`Direction`).
    /// `Direction.VERTICAL_CODEC` (`Direction`): `up` or `down`.
    pub fn parse_vertical(name: &str) -> Direction {
        match name.strip_prefix("minecraft:").unwrap_or(name) {
            "up" => Direction::Up,
            "down" => Direction::Down,
            other => panic!("vertical direction expected, got {other}"),
        }
    }

    pub const fn opposite(self) -> Direction {
        match self {
            Direction::Down => Direction::Up,
            Direction::Up => Direction::Down,
            Direction::North => Direction::South,
            Direction::South => Direction::North,
            Direction::West => Direction::East,
            Direction::East => Direction::West,
        }
    }

    /// `Direction.getAxis` (`Direction`).
    pub const fn axis(self) -> Axis {
        match self {
            Direction::Down | Direction::Up => Axis::Y,
            Direction::North | Direction::South => Axis::Z,
            Direction::West | Direction::East => Axis::X,
        }
    }

    /// `Direction.getSerializedName` (`Direction`) — the JSON /
    /// block-state property value.
    pub const fn name(self) -> &'static str {
        match self {
            Direction::Down => "down",
            Direction::Up => "up",
            Direction::North => "north",
            Direction::South => "south",
            Direction::West => "west",
            Direction::East => "east",
        }
    }

    pub fn parse(s: &str) -> Direction {
        match s {
            "down" => Direction::Down,
            "up" => Direction::Up,
            "north" => Direction::North,
            "south" => Direction::South,
            "west" => Direction::West,
            "east" => Direction::East,
            other => panic!("bad direction {other}"),
        }
    }

    /// `Direction.getRandom` (`Direction`).
    pub fn get_random(random: &mut dyn Rng) -> Direction {
        Direction::VALUES[random.next_int_bound(6) as usize]
    }

    /// `Direction.fromYRot` (`Direction`, `BY_3D_DATA` =
    /// `{SOUTH, WEST, NORTH, EAST}` at `Direction`).
    pub fn from_y_rot(y_rot: f32) -> Direction {
        const BY_3D_DATA: [Direction; 4] = [
            Direction::South,
            Direction::West,
            Direction::North,
            Direction::East,
        ];
        let index = crate::mth::floor_f32(y_rot / 90.0 + 0.5) & 3;
        BY_3D_DATA[(index.abs() % 4) as usize]
    }

    /// `Direction.fromAxisAndDirection`-style axis pick (`Direction`).
    pub const fn get(axis: Axis, positive: bool) -> Direction {
        match (axis, positive) {
            (Axis::X, false) => Direction::West,
            (Axis::X, true) => Direction::East,
            (Axis::Y, false) => Direction::Down,
            (Axis::Y, true) => Direction::Up,
            (Axis::Z, false) => Direction::North,
            (Axis::Z, true) => Direction::South,
        }
    }

    /// `Direction.getClockWise` (`Direction`).
    pub const fn get_clockwise(self) -> Direction {
        match self {
            Direction::North => Direction::East,
            Direction::East => Direction::South,
            Direction::South => Direction::West,
            Direction::West => Direction::North,
            Direction::Down => Direction::East,
            Direction::Up => Direction::East,
        }
    }

    /// `Direction.getCounterClockWise` (`Direction`).
    pub const fn get_counter_clockwise(self) -> Direction {
        match self {
            Direction::North => Direction::West,
            Direction::West => Direction::South,
            Direction::South => Direction::East,
            Direction::East => Direction::North,
            Direction::Down => Direction::West,
            Direction::Up => Direction::West,
        }
    }

    /// `Direction.Plane.HORIZONTAL.test(dir)` (`Direction`).
    pub const fn is_horizontal(self) -> bool {
        matches!(
            self,
            Direction::North | Direction::South | Direction::West | Direction::East
        )
    }

    /// `Direction.get3DDataValue` (`Direction`): the ordinal the
    /// block-shape dispatch keys on (`beichen_world::blocks::dir`).
    #[inline]
    pub const fn data3d(self) -> u8 {
        self as u8
    }

    /// `BlockBehaviour.UPDATE_SHAPE_ORDER` (`BlockBehaviour`):
    /// `[WEST, EAST, NORTH, SOUTH, DOWN, UP]` — the face order
    /// `Block.updateFromNeighbourShapes` applies (`Block`).
    pub const UPDATE_SHAPE_ORDER: [Direction; 6] = [
        Direction::West,
        Direction::East,
        Direction::North,
        Direction::South,
        Direction::Down,
        Direction::Up,
    ];
}

/// `net.minecraft.core.Direction.Axis` (`Direction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    /// The block-state property value (`Axis.getName`, `Direction`).
    pub const fn name(self) -> &'static str {
        match self {
            Axis::X => "x",
            Axis::Y => "y",
            Axis::Z => "z",
        }
    }

    /// `Axis.getRandom` (`Direction`).
    pub fn get_random(random: &mut dyn Rng) -> Axis {
        const VALUES: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];
        VALUES[random.next_int_bound(3) as usize]
    }

    /// `Axis.choose`/`getPositive` pinned to the axis
    /// (`Direction`).
    pub fn choose(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Axis::X => x,
            Axis::Y => y,
            Axis::Z => z,
        }
    }
}

// ---------------------------------------------------------------------------
// RNG abstraction
// ---------------------------------------------------------------------------

/// The vanilla `RandomSource` method surface the features use
/// (`RandomSource`). Implemented both for the plain
/// enum and for `WorldgenRandom`, whose `nextInt(bound)` goes through
/// `LegacyRandomSource`'s modulo path over its own `next(bits)`
/// (`WorldgenRandom`) — a different consumption pattern than
/// `XoroshiroRandomSource.nextInt(bound)`'s Lemire implementation.
pub trait Rng {
    #[track_caller]
    fn next_int(&mut self) -> i32;
    #[track_caller]
    fn next_int_bound(&mut self, bound: i32) -> i32;
    #[track_caller]
    fn next_long(&mut self) -> i64;
    #[track_caller]
    fn next_boolean(&mut self) -> bool;
    #[track_caller]
    fn next_float(&mut self) -> f32;
    #[track_caller]
    fn next_double(&mut self) -> f64;
    /// `RandomSource.nextGaussian` (`RandomSource`).
    #[track_caller]
    fn next_gaussian(&mut self) -> f64;
    /// Advance the RNG state by `n` `next_gaussian()` draws whose values are discarded.
    /// Bit-exact with calling `next_gaussian()` `n` times, but skips `libm::log`/`sqrt`
    /// on discarded polar pairs.
    #[inline]
    fn skip_gaussians(&mut self, n: usize) {
        for _ in 0..n {
            let _ = self.next_gaussian();
        }
    }
    #[track_caller]
    fn consume_count(&mut self, rounds: i32);

    /// Vanilla `WorldgenRandom.count` (`WorldgenRandom`) — the
    /// running low-level draw counter, read by the feature trace
    /// (`trace.rs`) at each log point. `None` for RNGs that are not a
    /// `WorldgenRandom`; the decorated path always is one.
    #[inline]
    fn draw_count(&self) -> Option<i32> {
        None
    }

    /// `RandomSource.nextIntBetweenInclusive` (`RandomSource`).
    #[inline]
    fn next_int_between(&mut self, min: i32, max_inclusive: i32) -> i32 {
        self.next_int_bound(max_inclusive - min + 1) + min
    }

    /// The concrete `mc_random::RandomSource` behind this `Rng`, when there is
    /// one: `FossilFeature.place` must hand the live feature random to
    /// `StructurePlaceSettings.setRandom` (`FossilFeature`), and the
    /// structure-template surface (`StructurePlaceSettings.getRandom`,
    /// processors) is typed on `RandomSource`. Feature RNGs that are not backed
    /// by one (a bare `dyn Rng` in a unit test) return `None`, and template
    /// placement cannot run.
    fn as_random_source(&mut self) -> Option<&mut mc_random::RandomSource> {
        None
    }
}

impl Rng for RandomSource {
    #[inline]
    fn next_int(&mut self) -> i32 {
        RandomSource::next_int(self)
    }
    #[inline]
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        RandomSource::next_int_bound(self, bound)
    }
    #[inline]
    fn next_long(&mut self) -> i64 {
        RandomSource::next_long(self)
    }
    #[inline]
    fn next_boolean(&mut self) -> bool {
        RandomSource::next_boolean(self)
    }
    #[inline]
    fn next_float(&mut self) -> f32 {
        RandomSource::next_float(self)
    }
    #[inline]
    fn next_double(&mut self) -> f64 {
        RandomSource::next_double(self)
    }
    #[inline]
    fn next_gaussian(&mut self) -> f64 {
        RandomSource::next_gaussian(self)
    }
    #[inline]
    fn consume_count(&mut self, rounds: i32) {
        RandomSource::consume_count(self, rounds)
    }
    #[inline]
    fn as_random_source(&mut self) -> Option<&mut mc_random::RandomSource> {
        Some(self)
    }
}

/// `WorldgenRandom` used as a `RandomSource` for decoration
/// (`ChunkGenerator.applyBiomeDecoration`'s
/// `new WorldgenRandom(new XoroshiroRandomSource(...))`).
///
/// Vanilla resolves the inherited `nextGaussian()` through `LegacyRandomSource`'s
/// `MarsagliaPolarGaussian`, and `WorldgenRandom.setSeed` only delegates to the
/// wrapped source (`WorldgenRandom`) — it never calls
/// `super.setSeed`, so the gaussian cache is *not* cleared by
/// `setFeatureSeed`/`setDecorationSeed` (`LegacyRandomSource` is
/// shadowed). The wrapper carries that cache explicitly.
pub struct FeatureRng {
    inner: WorldgenRandom,
    gaussian: Gaussian,
}

impl FeatureRng {
    pub fn new(inner: WorldgenRandom) -> Self {
        Self {
            inner,
            gaussian: Gaussian::new(),
        }
    }

    /// The wrapped `WorldgenRandom.count` — the running draw counter
    /// (`WorldgenRandom`).
    pub fn count(&self) -> i32 {
        self.inner.count
    }

    /// `WorldgenRandom.setSeed` (`WorldgenRandom`) — deliberately
    /// leaves `gaussian` untouched.
    pub fn set_seed(&mut self, seed: i64) {
        self.inner.set_seed(seed);
    }

    /// `WorldgenRandom.setDecorationSeed` (`WorldgenRandom`).
    pub fn set_decoration_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
        self.inner.set_decoration_seed(seed, chunk_x, chunk_z)
    }

    /// `WorldgenRandom.setFeatureSeed` (`WorldgenRandom`).
    pub fn set_feature_seed(&mut self, seed: i64, index: i32, step: i32) {
        self.inner.set_feature_seed(seed, index, step);
    }

    /// The wrapped `WorldgenRandom` — structure placement takes it directly
    /// (`StructureStart.placeInChunk`'s `random` parameter is vanilla's
    /// `WorldgenRandom` instance).
    pub fn worldgen_random_mut(&mut self) -> &mut WorldgenRandom {
        &mut self.inner
    }
}

impl Rng for FeatureRng {
    #[inline]
    #[track_caller]
    fn next_int(&mut self) -> i32 {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next_int()
    }
    #[inline]
    #[track_caller]
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next_int_bound(bound)
    }
    #[inline]
    #[track_caller]
    fn next_long(&mut self) -> i64 {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next_long()
    }
    /// `LegacyRandomSource.nextBoolean` = `next(1) != 0` (`LegacyRandomSource`).
    #[inline]
    #[track_caller]
    fn next_boolean(&mut self) -> bool {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next(1) != 0
    }
    #[inline]
    #[track_caller]
    fn next_float(&mut self) -> f32 {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next_float()
    }
    #[inline]
    #[track_caller]
    fn next_double(&mut self) -> f64 {
        crate::feature::trace::note_site(Location::caller());
        self.inner.next_double()
    }
    #[inline]
    #[track_caller]
    fn next_gaussian(&mut self) -> f64 {
        crate::feature::trace::note_site(Location::caller());
        self.gaussian.next(|| self.inner.next_double())
    }
    #[inline]
    fn skip_gaussians(&mut self, n: usize) {
        self.gaussian.skip(n, || self.inner.next_double());
    }
    #[inline]
    #[track_caller]
    fn consume_count(&mut self, rounds: i32) {
        crate::feature::trace::note_site(Location::caller());
        self.inner.consume_count(rounds)
    }

    #[inline]
    fn draw_count(&self) -> Option<i32> {
        Some(self.inner.count)
    }

    /// The wrapped `WorldgenRandom`'s source — the live decoration stream
    /// (`FossilFeature.place` hands it to `StructurePlaceSettings`).
    #[inline]
    fn as_random_source(&mut self) -> Option<&mut mc_random::RandomSource> {
        Some(self.inner.inner_mut())
    }
}

/// `MarsagliaPolarGaussian` (`MarsagliaPolarGaussian`).
pub struct Gaussian {
    next_next_gaussian: f64,
    have_next_next_gaussian: bool,
}

impl Gaussian {
    pub fn new() -> Self {
        Self {
            next_next_gaussian: 0.0,
            have_next_next_gaussian: false,
        }
    }

    /// `MarsagliaPolarGaussian.reset` (`MarsagliaPolarGaussian`).
    pub fn reset(&mut self) {
        self.have_next_next_gaussian = false;
    }

    /// `MarsagliaPolarGaussian.nextGaussian` (`MarsagliaPolarGaussian`).
    pub fn next(&mut self, mut next_double: impl FnMut() -> f64) -> f64 {
        if self.have_next_next_gaussian {
            self.have_next_next_gaussian = false;
            return self.next_next_gaussian;
        }
        let (x, y, radius_squared) = loop {
            let x = 2.0 * next_double() - 1.0;
            let y = 2.0 * next_double() - 1.0;
            let radius_squared = x * x + y * y;
            if radius_squared < 1.0 && radius_squared != 0.0 {
                break (x, y, radius_squared);
            }
        };
        // `Math.sqrt(-2.0 * Math.log(radiusSquared) / radiusSquared)`
        // (`MarsagliaPolarGaussian`) — hardware IEEE-754 `f64::sqrt` matches `StrictMath.sqrt`
        // to the bit for all positive finite inputs; `libm::log` keeps `StrictMath.log` parity.
        let multiplier = (-2.0 * libm::log(radius_squared) / radius_squared).sqrt();
        self.next_next_gaussian = y * multiplier;
        self.have_next_next_gaussian = true;
        x * multiplier
    }

    /// Consume `n` Gaussian draws whose outputs are ignored, preserving the exact
    /// underlying RNG stream and cached `next_next_gaussian` state while skipping
    /// `libm::log` and `sqrt` for every complete discarded pair.
    #[inline]
    pub fn skip(&mut self, mut n: usize, mut next_double: impl FnMut() -> f64) {
        if n == 0 {
            return;
        }
        if self.have_next_next_gaussian {
            self.have_next_next_gaussian = false;
            n -= 1;
        }
        while n >= 2 {
            loop {
                let x = 2.0 * next_double() - 1.0;
                let y = 2.0 * next_double() - 1.0;
                let radius_squared = x * x + y * y;
                if radius_squared < 1.0 && radius_squared != 0.0 {
                    break;
                }
            }
            n -= 2;
        }
        if n == 1 {
            let _ = self.next(next_double);
        }
    }
}

impl Default for Gaussian {
    fn default() -> Self {
        Self::new()
    }
}

/// `Mth.normal(random, mean, deviation)` (`Mth`).
#[inline]
pub fn normal(random: &mut dyn Rng, mean: f32, deviation: f32) -> f32 {
    mean + random.next_gaussian() as f32 * deviation
}

/// `Mth.normal` double overload (`Mth`).
#[inline]
pub fn normal_d(random: &mut dyn Rng, mean: f64, deviation: f64) -> f64 {
    mean + random.next_gaussian() * deviation
}

/// `Mth.nextInt(random, min, max)` (`Mth`).
#[inline]
pub fn next_int_between(random: &mut dyn Rng, min: i32, max_inclusive: i32) -> i32 {
    if min >= max_inclusive {
        min
    } else {
        random.next_int_bound(max_inclusive - min + 1) + min
    }
}

/// `Mth.randomBetweenInclusive` (`Mth`).
#[inline]
pub fn random_between_inclusive(random: &mut dyn Rng, min: i32, max_inclusive: i32) -> i32 {
    random.next_int_bound(max_inclusive - min + 1) + min
}

/// `Mth.nextDouble(random, min, max)` (`Mth`).
#[inline]
pub fn next_double_between(random: &mut dyn Rng, min: f64, max: f64) -> f64 {
    if min >= max {
        min
    } else {
        random.next_double() * (max - min) + min
    }
}

/// `Mth.nextFloat(random, min, max)` (`Mth`).
#[inline]
pub fn next_float_between(random: &mut dyn Rng, min: f32, max: f32) -> f32 {
    if min >= max {
        min
    } else {
        random.next_float() * (max - min) + min
    }
}

// ---------------------------------------------------------------------------
// Level access + placement context
// ---------------------------------------------------------------------------

/// Generator parameters the features read (`WorldGenerationContext` +
/// `ChunkGenerator.getSeaLevel/getBiomeSource`).
#[derive(Clone, Debug)]
pub struct WorldgenContext {
    /// `ChunkGenerator.getMinY()` (`ChunkGenerator`).
    pub min_y: i32,
    /// `WorldGenerationContext.getGenDepth()` (`WorldGenerationContext`).
    pub gen_depth: i32,
    /// `ChunkGenerator.getSeaLevel()` (`ChunkGenerator`).
    pub sea_level: i32,
    /// `Level.getSeed()`.
    pub seed: i64,
    /// `NoiseGeneratorSettings.useLegacyRandomSource()` — selects the
    /// `WorldgenAlgorithm` for the region random
    /// (`WorldGenRegion`'s `getOrCreateRandomFactory` derives from
    /// the level's `RandomState`, which was built with this flag).
    pub use_legacy_random: bool,
    /// Per-biome `Biome.ClimateSettings`, indexed by the (overlaid) synced
    /// biome id (W11: the datapack overlay's table when packs are applied).
    pub climates: std::sync::Arc<[crate::biome_source::BiomeClimate]>,
}

impl WorldgenContext {
    /// `WorldGenerationContext.resolveY(VerticalAnchor)` inputs.
    #[inline]
    pub fn min_gen_y(&self) -> i32 {
        self.min_y
    }

    /// The context a generator's settings produce — `GenDriver::new`'s
    /// construction (`chunkgen/driver.rs`), shared with the live-level
    /// adapter (`ServerLevel`'s `WorldGenLevel` bridge) which has the
    /// settings but no generator.
    pub fn for_settings(
        settings: &crate::chunk::NoiseGeneratorSettings,
        data: &crate::worldgen_data::WorldgenData,
        seed: i64,
    ) -> Self {
        WorldgenContext {
            min_y: settings.min_y,
            gen_depth: settings.height,
            sea_level: settings.sea_level,
            seed,
            use_legacy_random: settings.use_legacy_random_source,
            climates: std::sync::Arc::from(data.climates()),
        }
    }

    /// [`Self::for_settings`] for a dimension preset (`"overworld"` /
    /// `"nether"` / `"end"`) under `data` — the live levels build one per
    /// dimension at boot (`ServerLevel.getChunkSource().getGenerator()`'s
    /// settings for `getSeaLevel` etc.).
    pub fn for_preset(
        data: &crate::worldgen_data::WorldgenData,
        preset: &str,
        seed: i64,
    ) -> Self {
        let settings_id = data.settings_for_preset(preset);
        let settings_json = data
            .noise_settings_json(&settings_id)
            .unwrap_or_else(|| panic!("no noise settings for {settings_id}"));
        let settings = crate::chunk::NoiseGeneratorSettings::from_json(
            &serde_json::from_str::<serde_json::Value>(&settings_json).expect("noise settings JSON"),
        );
        Self::for_settings(&settings, data, seed)
    }
}

/// `WorldGenLevel` surface the features write through (`WorldGenLevel` +
/// the `WorldGenRegion` subset they use, `WorldGenRegion`).
/// Implemented by `FeatureRegion` (proto chunks, this crate) and the live
/// `ServerLevel` bridge (`beichen_server::gameplay::live_features`).
pub trait FeatureLevel {
    /// `WorldGenRegion.getRandom()` (`WorldGenRegion`): the region's positional random. `level.getRandom()`
    /// callers draw from it, e.g. `MossyCarpetBlock.placeAt` (`SimpleBlockFeature`), not from the feature random.
    /// `None` for levels without a region.
    fn region_random(&mut self) -> Option<&mut mc_random::RandomSource> {
        None
    }
    /// The runtime worldgen data (datapack overlay) of this level, `None` for
    /// the embedded registries. Feature placers that resolve structure
    /// templates or processor lists (`TemplateFeature`, `FossilFeature`) read
    /// them through this, the way vanilla reads the level's
    /// `StructureTemplateManager` (`level.getLevel().getServer().getStructureManager()`).
    fn worldgen_data(&self) -> Option<std::sync::Arc<crate::worldgen_data::WorldgenData>> {
        None
    }
    /// `ticks.scheduleTick(pos, LeavesBlock, 1)` from a leaf's `updateShape`
    /// (`LeavesBlock`): the leaf's distance is recomputed by a block
    /// tick after generation. `FeatureRegion` records these so the reference's
    /// post-tick state can be reproduced; other levels have no tick queue.
    fn schedule_leaf_tick(&mut self, _pos: BlockPos) {}

    /// Whether [`Self::live_tree_shape`] can ever return `Some(_)`.
    /// Worldgen `FeatureRegion` returns `false` so tree face updates skip the vtable check.
    #[inline(always)]
    fn has_live_tree_shape(&self) -> bool {
        true
    }

    /// A growing tree in an already ticking level needs the host's shape
    /// rules and tick queues. Proto chunks use the generation rules instead.
    fn live_tree_shape(
        &mut self,
        _pos: BlockPos,
        _state: BlockState,
        _direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor: BlockState,
    ) -> Option<BlockState> {
        None
    }

    /// `ticks.scheduleTick(pos, fluid, 0)` from worldgen (`SpringFeature`, `GeodeFeature`): the
    /// fluid at `pos` ticks once the chunk is live. `FeatureRegion` records these on the chunk that holds `pos`;
    /// other levels have no tick queue.
    fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}

    /// Whether the column holding `pos` is light-initialised, i.e. `getRawBrightness(pos, 0)` answers 0 rather
    /// than 15 (`MushroomBlock.canSurvive`, `MushroomBlock`: `raw < 13`). A column with no sky-light
    /// section yet answers 15 (`SkyLightSectionStorage.getLightValue`). [`FeatureRegion`] answers from the
    /// decorated-before model (`decorated_before`); other levels have no light engine and answer lit.
    fn light_initialised_at(&self, _pos: BlockPos) -> bool {
        true
    }

    /// The host's `Block.updateFromNeighbourShapes` (see
    /// [`crate::structure::world::ShapeUpdater`]) — the shape pass
    /// `StructureTemplate.placeInWorld` runs for the feature templates
    /// (`TemplateFeature`, `FossilFeature`) as well as for structure
    /// pieces.
    fn shape_updater(&self) -> Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>> {
        None
    }

    /// Direct chunk/section fast path for `OreFeature.doPlace` on `FeatureRegion`.
    #[allow(clippy::too_many_arguments)]
    fn try_place_ore_fast(
        &mut self,
        _random: &mut dyn Rng,
        _config: &ore::OreConfiguration,
        _x0: f64,
        _x1: f64,
        _z0: f64,
        _z1: f64,
        _y0: f64,
        _y1: f64,
        _x_start: i32,
        _y_start: i32,
        _z_start: i32,
        _size_xz: i32,
        _size_y: i32,
    ) -> Option<bool> {
        None
    }

    /// Upper bound on `OCEAN_FLOOR_WG` across `[x_min..=x_max, z_min..=z_max]` when all
    /// overlapping chunks are resident in the region (`EG3`). `None` falls back to probes.
    fn max_ocean_floor_wg_in_box(
        &self,
        _x_min: i32,
        _x_max: i32,
        _z_min: i32,
        _z_max: i32,
    ) -> Option<i32> {
        None
    }

    /// Returns `true` when `SnowAndFreezeFeature` can be proven a complete no-op for the
    /// 16×16 chunk starting at `origin` (`FG6`): every biome in the 3×3 neighborhood is
    /// non-frozen and remains strictly warm enough to rain even at the highest `MotionBlocking`
    /// column in the center chunk.
    fn can_skip_freeze_top_layer(
        &mut self,
        _origin: BlockPos,
        _climates: &[crate::biome_source::BiomeClimate],
        _sea_level: i32,
    ) -> bool {
        false
    }

    /// `LevelReader.getBlockState` (`WorldGenRegion`): chunks
    /// outside the region are not readable.
    fn get_block_state(&self, pos: BlockPos) -> BlockState;

    /// `LevelReader.getFluidState`.
    fn get_fluid_state(&self, pos: BlockPos) -> FluidState;

    /// `WorldGenRegion.setBlock(pos, state, flags)` (`WorldGenRegion`):
    /// `false` when `ensureCanWrite` rejects the position.
    #[track_caller]
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: i32) -> bool;

    /// `WorldGenRegion.ensureCanWrite` (`WorldGenRegion`):
    /// `ConfiguredFeature.place` bails out before reading anything when the
    /// origin is outside the write radius.
    fn ensure_can_write(&self, pos: BlockPos) -> bool;

    /// `WorldGenRegion.getHeight(type, x, z)` (`WorldGenRegion`):
    /// `chunk.getHeight(type, x&15, z&15) + 1`.
    fn get_height(&mut self, map: HeightmapType, x: i32, z: i32) -> i32;

    /// Read-only heightmap query used by `BlockPredicate::BelowHeightmap`.
    /// Defaults to scanning the column from top to bottom via `get_block_state`;
    /// `FeatureRegion` and `LiveLevel` override it to read their live heightmaps.
    fn get_height_readonly(&self, map: HeightmapType, x: i32, z: i32) -> i32 {
        let min_y = self.min_y();
        let top_y = min_y + self.height() - 1;
        for y in (min_y..=top_y).rev() {
            let s = self.get_block_state(BlockPos::new(x, y, z));
            if !s.is_air() && map.is_opaque(s) {
                return y + 1;
            }
        }
        min_y
    }

    /// `LevelHeightAccessor.getMinY`.
    fn min_y(&self) -> i32;

    /// `LevelReader.getSeaLevel()`, needed by
    /// `WorldGenerationContext.seaLevel()` (`WorldGenerationContext`)
    /// for `VerticalAnchor.RelativeToSeaLevel` (`VerticalAnchor`).
    fn sea_level(&self) -> i32 {
        63
    }
    /// `LevelHeightAccessor.getHeight`.
    fn height(&self) -> i32;

    /// `LevelHeightAccessor.isOutsideBuildHeight` (`LevelHeightAccessor`).
    #[inline]
    fn is_outside_build_height(&self, y: i32) -> bool {
        y < self.min_y() || y >= self.min_y() + self.height()
    }

    /// `LevelWriter.setBlockToAir`-style removal used by
    /// `Feature.markAboveForPostProcessing`.
    fn mark_pos_for_post_processing(&mut self, pos: BlockPos);

    /// `LevelReader.getBiome(pos)` → `BiomeManager.getBiome`
    /// (`BiomeManager`); returns the synced `worldgen/biome` id.
    /// A read: `BlockPredicate::test` (`MatchingBiomesPredicate`)
    /// needs it through a shared reference.
    fn get_biome(&self, pos: BlockPos) -> u16;

    /// `WorldGenRegion.getBlockEntity(pos)` — the block entity's NBT for
    /// in-place edits (`MonsterRoomFeature` writing the dungeon spawner's
    /// `SpawnData.entity.id`, `MonsterRoomFeature`).
    /// Default: no block-entity store.
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut mc_nbt::Compound> {
        let _ = pos;
        None
    }

    /// `LevelReader.getBlockEntity(pos)` — the BE compound at `pos`, or a
    /// fresh one carrying the block's BE id for a cell whose block owns a BE
    /// (`newBlockEntity`). Default: `None` (a region without a BE store).
    fn block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        let _ = pos;
        None
    }

    /// The `newBlockEntity` half of [`FeatureLevel::block_entity_nbt`]: a
    /// skeleton compound (`id`/`x`/`y`/`z`) for a placed block whose type owns
    /// a block entity, `None` otherwise.
    fn new_block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        let _ = pos;
        None
    }

    /// Merge a template's BE data into the cell's block entity
    /// (`BlockEntity.loadWithComponents`, `StructureTemplate`).
    /// Default: dropped.
    fn merge_block_entity_nbt(&mut self, pos: BlockPos, nbt: &mc_nbt::Compound) {
        let _ = (pos, nbt);
    }

    /// `RandomizableContainer.setLootTable(ResourceKey, seed)`
    /// (`RandomizableContainer`) — the chest a structure template
    /// places carries its pending loot table and seed
    /// (`StructureTemplate.placeInWorld` → `StructurePiece.createChest`,
    /// `StructurePiece`; `BlockEntity.loadWithComponents` stores
    /// them on the BE). A level without a block-entity store (the worldgen
    /// region) records them here instead; default: dropped, matching the
    /// region's absent BE store.
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        let _ = (pos, loot_table, seed);
    }

    /// `WorldGenLevel.addFreshEntity` for entity-producing features
    /// (`EndSpikeFeature.placeSpike` creates the spike crystal,
    /// `EndSpikeFeature`): queue `entity` onto the proto chunk
    /// at `chunk` — `ServerLevelAccessor.addFreshEntity` writes to the
    /// *entity's* chunk, any status (`WorldGenRegion.addFreshEntity`,
    /// `WorldGenRegion`). The entity becomes live when the chunk turns
    /// `FULL` (`ChunkStatusTasks.postLoadProtoChunk` →
    /// `addWorldGenChunkEntities`). Default: no-op for levels without an
    /// entity store.
    fn add_entity(&mut self, chunk: (i32, i32), entity: crate::structure::world::GeneratedEntity) {
        let _ = (chunk, entity);
    }
}

/// `FeaturePlaceContext` (`FeaturePlaceContext`).
pub struct FeaturePlaceContext<'a> {
    /// `topFeature()` — `Some(placed feature registry index)` for a feature
    /// placed through `PlacedFeature.placeWithBiomeCheck`, `None` for the
    /// nested placement path of `RandomSelectorFeature` (`PlacedFeature`).
    pub top_feature: Option<u32>,
    pub level: &'a mut dyn FeatureLevel,
    pub worldgen: &'a WorldgenContext,
    /// The full `configured_feature`/`placed_feature` registry (nested
    /// `random_selector` / `simple_random_selector` configs resolve through it).
    pub registry: &'a registry::FeatureRegistry,
    /// `WorldGenRegion`'s decoration `RandomSource`.
    pub random: &'a mut dyn Rng,
    /// `origin` — the position a `PlacementModifier` chain produced.
    pub origin: BlockPos,
}

impl<'a> FeaturePlaceContext<'a> {
    /// `Feature.setBlock(level, pos, state)` → `level.setBlock(pos, state, 3)`
    /// (`Feature`).
    #[inline]
    pub fn set_block(&mut self, pos: BlockPos, state: BlockState) {
        self.level.set_block(pos, state, 3);
    }

    /// `Feature.safeSetBlock` (`Feature`).
    pub fn safe_set_block(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        can_replace: &dyn Fn(BlockState) -> bool,
    ) {
        if can_replace(self.level.get_block_state(pos)) {
            self.level.set_block(pos, state, 2);
        }
    }

    /// `Feature.markAboveForPostProcessing` (`Feature`).
    pub fn mark_above_for_post_processing(&mut self, place_pos: BlockPos) {
        for i in 0..2 {
            let pos = place_pos.offset(0, i + 1, 0);
            if self.level.get_block_state(pos).is_air() {
                return;
            }
            self.level.mark_pos_for_post_processing(pos);
        }
    }

    #[inline]
    pub fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.level.get_block_state(pos)
    }

    #[inline]
    pub fn is_outside_build_height(&self, y: i32) -> bool {
        self.level.is_outside_build_height(y)
    }

    /// `Feature.checkNeighbors` (`Feature`).
    pub fn check_neighbors(
        &self,
        pos: BlockPos,
        predicate: &dyn Fn(BlockState) -> bool,
    ) -> bool {
        for dir in Direction::VALUES {
            if predicate(self.level.get_block_state(pos.relative(dir))) {
                return true;
            }
        }
        false
    }

    /// `Feature.isAdjacentToAir` (`Feature`).
    pub fn is_adjacent_to_air(&self, pos: BlockPos) -> bool {
        self.check_neighbors(pos, &|s| s.is_air())
    }
}

// Re-exported here so feature implementations can `use crate::feature::*`.
pub use blocks::{FluidState, HeightmapType};
