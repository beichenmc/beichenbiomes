//! `feature/VegetationPatchFeature`, `feature/WaterloggedVegetationPatchFeature`,
//! `feature/SculkPatchFeature`, `feature/MultifaceGrowthFeature`,
//! `feature/UnderwaterMagmaFeature`, their `configurations/* Java`, and the
//! block helpers they call: `world/level/block/MultifaceBlock`,
//! `MultifaceSpreader`, `GlowLichenBlock`, `SculkVeinBlock`,
//! `SculkBlock`, `SculkBehaviour`, `SculkSpreader` and
//! `world/level/levelgen/Column`.

use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos};
use serde_json::Value;

use crate::feature::blocks::{self, BlockSet};
use crate::feature::config::PlacedRef;
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::{Axis, Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng};
use crate::surface_rules::CaveSurface;

// ---------------------------------------------------------------------------
// Shape helpers (`Block.isFaceFull` / `getFaceOcclusionShape`)
// ---------------------------------------------------------------------------

/// `Block.isFaceFull(shape, direction)` (`Block`) over the
/// extracted AABB state shapes.
///
/// Vanilla discretises every state shape on the 1/16 grid and slices the layer
/// adjacent to the block boundary (`VoxelShape.getFaceShape` +
/// `calculateFace`, `VoxelShape`); `Block.isShapeFullBlock`
/// (`Block`) then asks whether that slice is the whole block. For
/// grid-aligned shapes this is equivalent to "the shape's outermost 1/16 layer
/// on `direction`'s face covers the full 16×16 face", which is what this
/// computes from the extracted AABB union.
fn shape_face_full(shapes: &[Aabb], direction: Direction) -> bool {
    if shapes.is_empty() {
        return false;
    }
    const OUTER: f64 = 15.5 / 16.0;
    const INNER: f64 = 0.5 / 16.0;
    for u in 0..16 {
        for v in 0..16 {
            let uc = (u as f64 + 0.5) / 16.0;
            let vc = (v as f64 + 0.5) / 16.0;
            let (x, y, z) = match direction {
                Direction::Down => (uc, INNER, vc),
                Direction::Up => (uc, OUTER, vc),
                Direction::North => (uc, vc, INNER),
                Direction::South => (uc, vc, OUTER),
                Direction::West => (INNER, uc, vc),
                Direction::East => (OUTER, uc, vc),
            };
            let covered = shapes.iter().any(|b| {
                b.min_x <= x
                    && x <= b.max_x
                    && b.min_y <= y
                    && y <= b.max_y
                    && b.min_z <= z
                    && z <= b.max_z
            });
            if !covered {
                return false;
            }
        }
    }
    true
}

/// `Block.isFaceFull(state.getBlockSupportShape(level, pos), direction)` — the
/// first term of `MultifaceBlock.canAttachTo` (`MultifaceBlock`).
///
/// `BlockBehaviour.getBlockSupportShape` (`BlockBehaviour`)
/// defaults to the collision shape; the overrides are:
/// * `LeavesBlock` → `Shapes.empty()` (`LeavesBlock`),
/// * `ChorusFlowerBlock` → `Block.column(14.0, 0.0, 15.0)`
///   (`ChorusFlowerBlock`), never face-full,
/// * `FenceGateBlock` → a gate column when closed, empty when open
///   (`FenceGateBlock`), never face-full,
/// * `SoulSandBlock` / `MudBlock` → `Shapes.block()` (`SoulSandBlock`,
///   `MudBlock`),
/// * `SnowLayerBlock` → `SHAPES[layers]`, a full-width column of
///   `layers * 2 / 16` height (`SnowLayerBlock`),
/// * the hanging signs → their outline shape (`CeilingHangingSignBlock`,
///   `WallHangingSignBlock`).
/// This reproduces the extracted `isFaceSturdy(.., SupportType.FULL)` bits
/// exactly for every state × face.
fn support_shape_face_full(state: BlockState, direction: Direction) -> bool {
    let name = blocks::block_name(state);
    if name.ends_with("_leaves")
        || name == "minecraft:chorus_flower"
        || name.ends_with("_fence_gate")
    {
        return false;
    }
    if name == "minecraft:soul_sand" || name == "minecraft:mud" {
        return true;
    }
    if name == "minecraft:snow" {
        let layers: f64 = state
            .property("layers")
            .unwrap_or_else(|| panic!("snow without layers"))
            .parse()
            .unwrap();
        let height = layers * 2.0 / 16.0;
        return shape_face_full(&[Aabb::new(0.0, 0.0, 0.0, 1.0, height, 1.0)], direction);
    }
    if name.ends_with("hanging_sign") {
        return shape_face_full(state.outline_shape(), direction);
    }
    shape_face_full(state.collision_shape(), direction)
}

/// Precomputed per-BlockState face flags (`FG6`):
/// bits `0..6` = `can_attach_to_face(state, dir)` (`dir` towards neighbour),
/// bits `6..12` = `is_visible_from_outside(state, dir)`.
/// Replaces repeated 256-iteration floating-point `shape_face_full` scans with 1 LUT load.
static PATCH_FACE_LUT: std::sync::LazyLock<Box<[u16]>> = std::sync::LazyLock::new(|| {
    let count = BlockState::count();
    let mut lut = vec![0u16; count];
    for raw in 0..count {
        let state = BlockState(raw as u16);
        let solid_render = state.physics().solid_render;
        let col_shapes = state.collision_shape();
        let occ_shapes = state.occlusion_shape();
        let mut bits = 0u16;
        for (di, &dir) in Direction::VALUES.iter().enumerate() {
            let face = dir.opposite();
            if support_shape_face_full(state, face) || shape_face_full(col_shapes, face) {
                bits |= 1u16 << di;
            }
            if !(solid_render || shape_face_full(occ_shapes, dir)) {
                bits |= 1u16 << (di + 6);
            }
        }
        lut[raw] = bits;
    }
    lut.into_boxed_slice()
});

#[inline(always)]
fn dir_bit_index(dir: Direction) -> usize {
    match dir {
        Direction::Down => 0,
        Direction::Up => 1,
        Direction::North => 2,
        Direction::South => 3,
        Direction::West => 4,
        Direction::East => 5,
    }
}

/// `MultifaceBlock.canAttachTo` (`MultifaceBlock`):
/// `Block.isFaceFull(neighbourState.getBlockSupportShape(level, pos), dir.getOpposite())
///  || Block.isFaceFull(neighbourState.getCollisionShape(level, pos), dir.getOpposite())`.
#[inline(always)]
fn can_attach_to_face(state: BlockState, direction_towards_neighbour: Direction) -> bool {
    let bits = PATCH_FACE_LUT
        .get(state.0 as usize)
        .copied()
        .unwrap_or(0);
    (bits & (1u16 << dir_bit_index(direction_towards_neighbour))) != 0
}

/// `UnderwaterMagmaFeature.isVisibleFromOutside` (`UnderwaterMagmaFeature`):
/// `state.getFaceOcclusionShape(dir) == Shapes.empty() || !Block.isShapeFullBlock(faceShape)`.
#[inline(always)]
fn is_visible_from_outside(state: BlockState, direction: Direction) -> bool {
    let bits = PATCH_FACE_LUT
        .get(state.0 as usize)
        .copied()
        .unwrap_or(0);
    (bits & (1u16 << (dir_bit_index(direction) + 6))) != 0
}

// ---------------------------------------------------------------------------
// `java.util.HashSet<BlockPos>` iteration order
// ---------------------------------------------------------------------------

/// `Vec3i.hashCode()` (`Vec3i`) with `HashMap.hash`'s spread
/// (`h ^ (h >>> 16)`).
#[inline]
fn java_hash_pos(pos: BlockPos) -> usize {
    let h = pos
        .y
        .wrapping_add(pos.z.wrapping_mul(31))
        .wrapping_mul(31)
        .wrapping_add(pos.x);
    let h = h as u32;
    (h ^ (h >> 16)) as usize
}

/// `new HashSet<BlockPos>()` iteration order, emulated faithfully: default
/// `HashMap` table (16 slots, 0.75 load factor, doubling resize that preserves
/// each bucket's insertion order).
///
/// `VegetationPatchFeature.placeGroundPatch` returns a `HashSet` and
/// `distributeVegetation` (`VegetationPatchFeature`) walks it while
/// drawing one `nextFloat()` per position, so the bucket order is observable
/// through the placement RNG; `WaterloggedVegetationPatchFeature`
/// (`WaterloggedVegetationPatchFeature`) walks the same set again.
#[derive(Clone, Debug, Default)]
struct PosSet {
    buckets: Vec<Vec<BlockPos>>,
    threshold: usize,
    size: usize,
}

impl PosSet {
    /// `HashSet.add` (`HashMap.putVal` + `resize`). A bin that reaches nine nodes calls `treeifyBin`, which resizes
    /// instead of treeifying while the table is under 64 slots (`HashMap` `putVal`: `binCount >= TREEIFY_THRESHOLD - 1`;
    /// `treeifyBin`: `MIN_TREEIFY_CAPACITY`), before the `++size > threshold` check.
    fn add(&mut self, pos: BlockPos) -> bool {
        if self.buckets.is_empty() {
            self.buckets = vec![Vec::new(); 16];
            self.threshold = 12;
        }
        let index = java_hash_pos(pos) & (self.buckets.len() - 1);
        if self.buckets[index].contains(&pos) {
            return false;
        }
        self.buckets[index].push(pos);
        self.size += 1;
        if self.buckets[index].len() >= 9 && self.buckets.len() < 64 {
            self.resize();
        }
        if self.size > self.threshold {
            self.resize();
        }
        true
    }

    /// `HashMap.resize` (Java 8 `lo`/`hi` split, preserving relative order).
    fn resize(&mut self) {
        let old_cap = self.buckets.len();
        let new_cap = old_cap * 2;
        let mut new_buckets: Vec<Vec<BlockPos>> = vec![Vec::new(); new_cap];
        for (index, bucket) in std::mem::take(&mut self.buckets).into_iter().enumerate() {
            let mut lo = Vec::new();
            let mut hi = Vec::new();
            for pos in bucket {
                if java_hash_pos(pos) & old_cap == 0 {
                    lo.push(pos);
                } else {
                    hi.push(pos);
                }
            }
            new_buckets[index] = lo;
            new_buckets[index + old_cap] = hi;
        }
        self.buckets = new_buckets;
        // `newThr = oldThr << 1` (16→12, 32→24, 64→48, …).
        self.threshold = new_cap * 3 / 4;
    }

    fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Table order, `HashMap` slot ascending with each bucket's list in
    /// insertion order.
    fn iter(&self) -> impl Iterator<Item = &BlockPos> {
        self.buckets.iter().flatten()
    }
}

/// `Util.shuffle` (`Util`) — the Fisher-Yates variant all
/// `shuffledCopy`/`toShuffledList` callers use, so every shuffled list
/// consumes the same `nextInt` sequence as vanilla.
fn java_shuffle<T>(list: &mut [T], random: &mut dyn Rng) {
    let size = list.len();
    let mut i = size;
    while i > 1 {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
}

/// `Direction.allShuffled` (`Direction`), stack-allocated.
#[inline]
fn shuffled_directions(random: &mut dyn Rng) -> [Direction; 6] {
    let mut list = Direction::VALUES;
    java_shuffle(&mut list, random);
    list
}

/// `Vec3i.distSqr` (`Vec3i`).
#[inline]
fn dist_sqr(a: BlockPos, b: BlockPos) -> f64 {
    let dx = (a.x - b.x) as f64;
    let dy = (a.y - b.y) as f64;
    let dz = (a.z - b.z) as f64;
    dx * dx + dy * dy + dz * dz
}

/// `Vec3i.distManhattan` (`Vec3i`) — the float sum truncates.
fn dist_manhattan(a: BlockPos, b: BlockPos) -> i32 {
    let xd = (a.x - b.x).abs() as f32;
    let yd = (a.y - b.y).abs() as f32;
    let zd = (a.z - b.z).abs() as f32;
    (xd + yd + zd) as i32
}

/// `Vec3i.closerThan` (`Vec3i`).
fn closer_than(a: BlockPos, b: BlockPos, distance: f64) -> bool {
    dist_sqr(a, b) < distance * distance
}

/// `CaveSurface.getDirection()` (`CaveSurface`).
fn surface_direction(surface: CaveSurface) -> Direction {
    match surface {
        CaveSurface::Floor => Direction::Down,
        CaveSurface::Ceiling => Direction::Up,
    }
}

/// `Direction.Plane.HORIZONTAL` (`Direction`) — the plane keeps the
/// literal `{NORTH, EAST, SOUTH, WEST}` order (unlike the `Direction.values()`
/// order kept by `Direction::HORIZONTAL` in `mod.rs`), and
/// `MultifaceGrowthConfiguration`'s `validDirections` /
/// `UnderwaterMagmaFeature`'s neighbour loop walk it in that order.
const HORIZONTAL_PLANE: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

// ---------------------------------------------------------------------------
// `minecraft:vegetation_patch` / `minecraft:waterlogged_vegetation_patch`
// ---------------------------------------------------------------------------

/// `VegetationPatchConfiguration` (`VegetationPatchConfiguration`).
#[derive(Clone, Debug)]
pub struct VegetationPatchConfiguration {
    /// `replaceable` — the `HolderSet<Block>` (`RegistryCodecs.homogeneousList`,
    /// `VegetationPatchConfiguration`: `#namespace:path` or an inline
    /// block list).
    pub replaceable: BlockSet,
    /// `ground_state`.
    pub ground_state: BlockStateProvider,
    /// `vegetation_feature`.
    pub vegetation_feature: PlacedRef,
    /// `surface` (`CaveSurface.CODEC`).
    pub surface: CaveSurface,
    /// `depth` (`IntProviders.codec(1, 128)`).
    pub depth: IntProvider,
    /// `extra_bottom_block_chance`.
    pub extra_bottom_block_chance: f32,
    /// `vertical_range` (`Codec.intRange(1, 256)`).
    pub vertical_range: i32,
    /// `vegetation_chance`.
    pub vegetation_chance: f32,
    /// `xz_radius`.
    pub xz_radius: IntProvider,
    /// `extra_edge_column_chance`.
    pub extra_edge_column_chance: f32,
}

impl VegetationPatchConfiguration {
    /// `VegetationPatchConfiguration.CODEC` (`VegetationPatchConfiguration`).
    pub fn parse(v: &Value) -> Self {
        let surface = match v["surface"].as_str().unwrap_or_else(|| panic!("surface missing")) {
            "floor" => CaveSurface::Floor,
            "ceiling" => CaveSurface::Ceiling,
            other => panic!("unknown cave surface {other}"),
        };
        Self {
            replaceable: BlockSet::parse(&v["replaceable"]),
            ground_state: BlockStateProvider::parse(&v["ground_state"]),
            vegetation_feature: PlacedRef::parse(&v["vegetation_feature"]),
            surface,
            depth: IntProvider::parse(&v["depth"]),
            extra_bottom_block_chance: v["extra_bottom_block_chance"].as_f64().unwrap() as f32,
            vertical_range: v["vertical_range"].as_i64().unwrap() as i32,
            vegetation_chance: v["vegetation_chance"].as_f64().unwrap() as f32,
            xz_radius: IntProvider::parse(&v["xz_radius"]),
            extra_edge_column_chance: v["extra_edge_column_chance"].as_f64().unwrap() as f32,
        }
    }
}

/// `VegetationPatchFeature.place` (`VegetationPatchFeature`).
pub fn place_vegetation_patch(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
) -> bool {
    place_patch(ctx, config, false)
}

/// `WaterloggedVegetationPatchFeature` (`WaterloggedVegetationPatchFeature`)
/// reuses the whole base body with the two overridden hooks.
pub fn place_waterlogged_vegetation_patch(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
) -> bool {
    place_patch(ctx, config, true)
}

/// Shared `place` body; `waterlogged` selects the
/// `WaterloggedVegetationPatchFeature.placeGroundPatch`/`placeVegetation`
/// overrides.
fn place_patch(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    waterlogged: bool,
) -> bool {
    let origin = ctx.origin;
    // `config.xzRadius.sample(random) + 1` twice, in order
    // (`VegetationPatchFeature`).
    let x_radius = config.xz_radius.sample(ctx.random) + 1;
    let z_radius = config.xz_radius.sample(ctx.random) + 1;
    let surface = if waterlogged {
        place_ground_patch_waterlogged(ctx, config, origin, x_radius, z_radius)
    } else {
        place_ground_patch(ctx, config, origin, x_radius, z_radius)
    };
    distribute_vegetation(ctx, config, &surface, waterlogged);
    !surface.is_empty()
}

/// `VegetationPatchFeature.placeGroundPatch` (`VegetationPatchFeature`).
fn place_ground_patch(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    origin: BlockPos,
    x_radius: i32,
    z_radius: i32,
) -> PosSet {
    let inwards = surface_direction(config.surface);
    let outwards = inwards.opposite();
    let mut surface = PosSet::default();

    for dx in -x_radius..=x_radius {
        let is_x_edge = dx == -x_radius || dx == x_radius;
        for dz in -z_radius..=z_radius {
            let is_z_edge = dz == -z_radius || dz == z_radius;
            let is_edge = is_x_edge || is_z_edge;
            let is_corner = is_x_edge && is_z_edge;
            let is_edge_but_not_corner = is_edge && !is_corner;
            // `!isCorner && (!isEdgeButNotCorner || chance != 0 && !(nextFloat() > chance))`
            // (`VegetationPatchFeature`): the float draw only happens
            // for non-corner edge columns on a non-zero chance.
            if is_corner {
                continue;
            }
            if is_edge_but_not_corner
                && (config.extra_edge_column_chance == 0.0
                    || ctx.random.next_float() > config.extra_edge_column_chance)
            {
                continue;
            }

            let mut pos = origin.offset(dx, 0, dz);
            let mut offset = 0;
            while ctx.level.get_block_state(pos).is_air() && offset < config.vertical_range {
                pos = pos.relative(inwards);
                offset += 1;
            }
            let mut count = 0;
            while !ctx.level.get_block_state(pos).is_air() && count < config.vertical_range {
                pos = pos.relative(outwards);
                count += 1;
            }

            let mut below_pos = pos.relative(inwards);
            let below_state = ctx.level.get_block_state(below_pos);
            if ctx.level.get_block_state(pos).is_air()
                && blocks::is_face_sturdy(below_state, outwards)
            {
                let depth = config.depth.sample(ctx.random)
                    + if config.extra_bottom_block_chance > 0.0
                        && ctx.random.next_float() < config.extra_bottom_block_chance
                    {
                        1
                    } else {
                        0
                    };
                let ground_pos = below_pos;
                if place_ground(ctx, config, &mut below_pos, depth) {
                    surface.add(ground_pos);
                }
            }
        }
    }

    surface
}

/// `VegetationPatchFeature.distributeVegetation` (`VegetationPatchFeature`).
fn distribute_vegetation(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    surface: &PosSet,
    waterlogged: bool,
) {
    for surface_pos in surface.iter() {
        if config.vegetation_chance > 0.0 && ctx.random.next_float() < config.vegetation_chance {
            if waterlogged {
                place_vegetation_waterlogged(ctx, config, *surface_pos);
            } else {
                place_vegetation(ctx, config, *surface_pos);
            }
        }
    }
}

/// `VegetationPatchFeature.placeVegetation` (`VegetationPatchFeature`).
pub fn place_vegetation(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    pos: BlockPos,
) -> bool {
    let target = pos.relative(surface_direction(config.surface).opposite());
    config
        .vegetation_feature
        .get(ctx.registry)
        .place(ctx.level, ctx.worldgen, ctx.registry, ctx.random, target)
}

/// `WaterloggedVegetationPatchFeature.placeVegetation`
/// (`WaterloggedVegetationPatchFeature`).
fn place_vegetation_waterlogged(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    placement_pos: BlockPos,
) -> bool {
    if place_vegetation(ctx, config, placement_pos.below(1)) {
        let placed = ctx.level.get_block_state(placement_pos);
        // `hasProperty(WATERLOGGED) && !getValue(WATERLOGGED)`.
        if placed.property("waterlogged") == Some("false") {
            let waterlogged = blocks::set_prop(placed, "waterlogged", "true");
            ctx.level.set_block(placement_pos, waterlogged, 2);
        }
        true
    } else {
        false
    }
}

/// `VegetationPatchFeature.placeGround` (`VegetationPatchFeature`).
fn place_ground(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    below_pos: &mut BlockPos,
    depth: i32,
) -> bool {
    let inwards = surface_direction(config.surface);
    for i in 0..depth {
        let state_to_place = config.ground_state.get_state(ctx.level, ctx.random, *below_pos);
        let below_state = ctx.level.get_block_state(*below_pos);
        if state_to_place.block() != below_state.block() {
            if !config.replaceable.matches_state(below_state) {
                return i != 0;
            }
            // `level.setBlock(belowPos, stateToPlace, 2)`.
            ctx.level.set_block(*below_pos, state_to_place, 2);
            *below_pos = below_pos.relative(inwards);
        }
    }
    true
}

/// `WaterloggedVegetationPatchFeature.placeGroundPatch`
/// (`WaterloggedVegetationPatchFeature`): base patch, then flood the
/// surface positions that have no exposed face.
fn place_ground_patch_waterlogged(
    ctx: &mut FeaturePlaceContext,
    config: &VegetationPatchConfiguration,
    origin: BlockPos,
    x_radius: i32,
    z_radius: i32,
) -> PosSet {
    let surface = place_ground_patch(ctx, config, origin, x_radius, z_radius);
    let mut water_surface = PosSet::default();
    for surface_pos in surface.iter() {
        if !is_exposed(ctx.level, *surface_pos) {
            water_surface.add(*surface_pos);
        }
    }
    for surface_pos in water_surface.iter() {
        // `level.setBlock(surfacePos, Blocks.WATER.defaultBlockState(), 2)`.
        ctx.level.set_block(*surface_pos, blocks::block("minecraft:water"), 2);
    }
    water_surface
}

/// `WaterloggedVegetationPatchFeature.isExposed`
/// (`WaterloggedVegetationPatchFeature`). The `surface` parameter of
/// the Java signature is unused.
fn is_exposed(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    is_exposed_direction(level, pos, Direction::North)
        || is_exposed_direction(level, pos, Direction::East)
        || is_exposed_direction(level, pos, Direction::South)
        || is_exposed_direction(level, pos, Direction::West)
        || is_exposed_direction(level, pos, Direction::Down)
}

/// `WaterloggedVegetationPatchFeature.isExposedDirection`
/// (`WaterloggedVegetationPatchFeature`).
fn is_exposed_direction(level: &dyn FeatureLevel, pos: BlockPos, direction: Direction) -> bool {
    let test_pos = pos.relative(direction);
    !blocks::is_face_sturdy(level.get_block_state(test_pos), direction.opposite())
}

// ---------------------------------------------------------------------------
// `MultifaceBlock` / `MultifaceSpreadeableBlock` / `MultifaceSpreader`
// ---------------------------------------------------------------------------

/// The two `MultifaceSpreadeableBlock`s a config can name
/// (`MultifaceGrowthConfiguration` rejects everything else).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultifaceKind {
    /// `Blocks.GLOW_LICHEN` (`GlowLichenBlock`).
    GlowLichen,
    /// `Blocks.SCULK_VEIN` (`SculkVeinBlock`).
    SculkVein,
}

impl MultifaceKind {
    /// The registry name (`Block` id).
    pub fn name(self) -> &'static str {
        match self {
            MultifaceKind::GlowLichen => "minecraft:glow_lichen",
            MultifaceKind::SculkVein => "minecraft:sculk_vein",
        }
    }

    /// `MultifaceGrowthConfiguration.validateBlock` (`MultifaceGrowthConfiguration`).
    pub fn from_name(name: &str) -> MultifaceKind {
        // `ResourceLocation` codec default: a bare name is `minecraft:<name>`.
        let name = if name.contains(':') {
            std::borrow::Cow::Borrowed(name)
        } else {
            std::borrow::Cow::Owned(format!("minecraft:{name}"))
        };
        match name.as_ref() {
            "minecraft:glow_lichen" => MultifaceKind::GlowLichen,
            "minecraft:sculk_vein" => MultifaceKind::SculkVein,
            other => panic!("growth block should be a multiface spreadeable block: {other}"),
        }
    }

    /// `Blocks.GLOW_LICHEN`/`Blocks.SCULK_VEIN`, resolved once: the spreaders
    /// compare blocks per placed face.
    fn block(self) -> Block {
        static GLOW_LICHEN: std::sync::LazyLock<Block> =
            std::sync::LazyLock::new(|| Block::from_name("minecraft:glow_lichen").unwrap());
        static SCULK_VEIN: std::sync::LazyLock<Block> =
            std::sync::LazyLock::new(|| Block::from_name("minecraft:sculk_vein").unwrap());
        match self {
            MultifaceKind::GlowLichen => *GLOW_LICHEN,
            MultifaceKind::SculkVein => *SCULK_VEIN,
        }
    }

    /// `MultifaceBlock.isFaceSupported` — `true` for both subclasses
    /// (`MultifaceBlock`).
    fn is_face_supported(self, _face: Direction) -> bool {
        true
    }
}

struct PatchLut {
    water_block: Block,
    water_default: BlockState,
    air_default: BlockState,
    sculk_block: Block,
    sculk_default: BlockState,
    sculk_vein_block: Block,
    sculk_catalyst_block: Block,
    sculk_sensor_block: Block,
    sculk_sensor_default: BlockState,
    sculk_sensor_waterlogged: BlockState,
    sculk_shrieker_block: Block,
    sculk_shrieker_wg: [BlockState; 2],
    sculk_shrieker_nowg: [BlockState; 2],
    moving_piston_block: Block,
    magma_default: BlockState,
    fire_bits: &'static [u64],
    sculk_replaceable: &'static [u64],
    sculk_replaceable_wg: &'static [u64],
    /// Per-`BlockState`: bit 7 = is multiface (`glow_lichen` or `sculk_vein`),
    /// bit 6 = waterlogged, bits 0..6 = face bitmask in `Direction::VALUES` order.
    multiface_bits: Box<[u8]>,
    /// Precomputed `glow_lichen` / `sculk_vein` states indexed by `(waterlogged << 6) | face_bits`.
    glow_lichen_states: [BlockState; 128],
    sculk_vein_states: [BlockState; 128],
}

static PATCH_LUT: std::sync::LazyLock<PatchLut> = std::sync::LazyLock::new(|| {
    let req = |name: &str| Block::from_name(name).unwrap();
    let water_block = req("minecraft:water");
    let glow_lichen_block = req("minecraft:glow_lichen");
    let sculk_block = req("minecraft:sculk");
    let sculk_vein_block = req("minecraft:sculk_vein");
    let sculk_catalyst_block = req("minecraft:sculk_catalyst");
    let sculk_sensor_block = req("minecraft:sculk_sensor");
    let sculk_shrieker_block = req("minecraft:sculk_shrieker");
    let moving_piston_block = req("minecraft:moving_piston");
    let magma_default = req("minecraft:magma_block").default_state();
    let sculk_sensor_default = sculk_sensor_block.default_state();
    let sculk_sensor_waterlogged = blocks::set_prop(sculk_sensor_default, "waterlogged", "true");
    let sh_wg = blocks::set_prop(sculk_shrieker_block.default_state(), "can_summon", "true");
    let sh_nowg = blocks::set_prop(sculk_shrieker_block.default_state(), "can_summon", "false");
    let sculk_shrieker_wg = [sh_wg, blocks::set_prop(sh_wg, "waterlogged", "true")];
    let sculk_shrieker_nowg = [sh_nowg, blocks::set_prop(sh_nowg, "waterlogged", "true")];

    let count = BlockState::count();
    let mut multiface_bits = vec![0u8; count];
    let mut glow_lichen_states = [glow_lichen_block.default_state(); 128];
    let mut sculk_vein_states = [sculk_vein_block.default_state(); 128];
    for raw in 0..count {
        let st = BlockState(raw as u16);
        let blk = st.block();
        if blk == glow_lichen_block || blk == sculk_vein_block {
            let mut bits = 0x80u8;
            if st.property("waterlogged") == Some("true") {
                bits |= 0x40;
            }
            for (di, &dir) in Direction::VALUES.iter().enumerate() {
                if st.property(dir.name()) == Some("true") {
                    bits |= 1u8 << di;
                }
            }
            multiface_bits[raw] = bits;
            let idx = (bits & 0x7F) as usize;
            if blk == glow_lichen_block {
                glow_lichen_states[idx] = st;
            } else {
                sculk_vein_states[idx] = st;
            }
        }
    }
    PatchLut {
        water_block,
        water_default: water_block.default_state(),
        air_default: BlockState::AIR,
        sculk_block,
        sculk_default: sculk_block.default_state(),
        sculk_vein_block,
        sculk_catalyst_block,
        sculk_sensor_block,
        sculk_sensor_default,
        sculk_sensor_waterlogged,
        sculk_shrieker_block,
        sculk_shrieker_wg,
        sculk_shrieker_nowg,
        moving_piston_block,
        magma_default,
        fire_bits: mc_data::tags::block_bitset("minecraft:fire").unwrap_or(&[]),
        sculk_replaceable: mc_data::tags::block_bitset("minecraft:sculk_replaceable").unwrap_or(&[]),
        sculk_replaceable_wg: mc_data::tags::block_bitset("minecraft:sculk_replaceable_world_gen")
            .unwrap_or(&[]),
        multiface_bits: multiface_bits.into_boxed_slice(),
        glow_lichen_states,
        sculk_vein_states,
    }
});

/// `MultifaceBlock.hasFace` (`MultifaceBlock`) — O(1) LUT lookup.
#[inline(always)]
fn multiface_has_face(state: BlockState, face_direction: Direction) -> bool {
    (PATCH_LUT.multiface_bits[state.0 as usize] & (1u8 << dir_bit_index(face_direction))) != 0
}

/// `MultifaceBlock.availableFaces` as a 6-bit mask in `Direction::VALUES` order.
#[inline(always)]
fn multiface_available_faces_mask(state: BlockState) -> u8 {
    let bits = PATCH_LUT.multiface_bits[state.0 as usize];
    if (bits & 0x80) == 0 {
        0
    } else {
        bits & 0x3F
    }
}

/// `MultifaceBlock.isValidStateForPlacement` (`MultifaceBlock`).
#[inline]
fn multiface_valid_state_for_placement(
    level: &dyn FeatureLevel,
    old_state: BlockState,
    placement_pos: BlockPos,
    placement_direction: Direction,
    kind: MultifaceKind,
) -> bool {
    if !kind.is_face_supported(placement_direction)
        || (old_state.block() == kind.block() && multiface_has_face(old_state, placement_direction))
    {
        return false;
    }
    let neighbour_pos = placement_pos.relative(placement_direction);
    let neighbour_state = level.get_block_state(neighbour_pos);
    can_attach_to_face(neighbour_state, placement_direction)
}

/// `MultifaceBlock.getStateForPlacement(BlockState, BlockGetter, BlockPos, Direction)`
/// (`MultifaceBlock`) — O(1) LUT state construction (zero string property lookups).
#[inline]
fn multiface_state_for_placement(
    old_state: BlockState,
    level: &dyn FeatureLevel,
    placement_pos: BlockPos,
    placement_direction: Direction,
    kind: MultifaceKind,
) -> Option<BlockState> {
    if !multiface_valid_state_for_placement(level, old_state, placement_pos, placement_direction, kind)
    {
        return None;
    }
    let lut = &*PATCH_LUT;
    let face_bit = 1u8 << dir_bit_index(placement_direction);
    let idx = if old_state.block() == kind.block() {
        ((lut.multiface_bits[old_state.0 as usize] & 0x7F) | face_bit) as usize
    } else if blocks::fluid_state_of(old_state).is_water() && old_state.physics().fluid_source {
        (0x40 | face_bit) as usize
    } else {
        face_bit as usize
    };
    Some(match kind {
        MultifaceKind::GlowLichen => lut.glow_lichen_states[idx],
        MultifaceKind::SculkVein => lut.sculk_vein_states[idx],
    })
}

/// `MultifaceSpreader.SpreadType` (`MultifaceSpreader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpreadType {
    SamePosition,
    SamePlane,
    WrapAround,
}

impl SpreadType {
    /// `SpreadType.getSpreadPos` (`MultifaceSpreader`).
    fn spread_pos(
        self,
        pos: BlockPos,
        spread_direction: Direction,
        from_face: Direction,
    ) -> SpreadPos {
        match self {
            SpreadType::SamePosition => SpreadPos {
                pos,
                face: spread_direction,
            },
            SpreadType::SamePlane => SpreadPos {
                pos: pos.relative(spread_direction),
                face: from_face,
            },
            SpreadType::WrapAround => SpreadPos {
                pos: pos.relative(spread_direction).relative(from_face),
                face: spread_direction.opposite(),
            },
        }
    }
}

/// `MultifaceSpreader.SpreadPos` (`MultifaceSpreader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SpreadPos {
    pos: BlockPos,
    face: Direction,
}

/// `MultifaceSpreader.DEFAULT_SPREAD_ORDER` (`MultifaceSpreader`).
const DEFAULT_SPREAD_ORDER: [SpreadType; 3] = [
    SpreadType::SamePosition,
    SpreadType::SamePlane,
    SpreadType::WrapAround,
];

/// `new SculkVeinSpreaderConfig(SpreadType.SAME_POSITION)`
/// (`SculkVeinBlock`).
const SAME_POSITION_SPREAD_ORDER: [SpreadType; 1] = [SpreadType::SamePosition];

/// A `MultifaceSpreader` plus the `SpreadConfig` subclass it was built with
/// (`MultifaceSpreader`, `SculkVeinBlock`).
#[derive(Clone, Copy)]
struct Spreader {
    kind: MultifaceKind,
    /// `DefaultSpreaderConfig` when `!vein_config`, `SculkVeinSpreaderConfig`
    /// otherwise.
    vein_config: bool,
    spread_types: &'static [SpreadType],
}

impl Spreader {
    /// `new MultifaceSpreader(multifaceBlock)` (`MultifaceSpreader`)
    /// for glow lichen.
    fn default_for(kind: MultifaceKind) -> Spreader {
        Spreader {
            kind,
            vein_config: false,
            spread_types: &DEFAULT_SPREAD_ORDER,
        }
    }

    /// `config.placeBlock.getSpreader()` (`MultifaceGrowthFeature`):
    /// `GlowLichenBlock.getSpreader` builds a `DefaultSpreaderConfig`
    /// (`GlowLichenBlock`), `SculkVeinBlock.getSpreader` the
    /// vein spreader (`SculkVeinBlock`).
    fn for_block(kind: MultifaceKind) -> Spreader {
        match kind {
            MultifaceKind::GlowLichen => Spreader::default_for(kind),
            MultifaceKind::SculkVein => Spreader::sculk_vein(),
        }
    }

    /// `SculkVeinBlock.getSpreader()` (`SculkVeinBlock`).
    fn sculk_vein() -> Spreader {
        Spreader {
            kind: MultifaceKind::SculkVein,
            vein_config: true,
            spread_types: &DEFAULT_SPREAD_ORDER,
        }
    }

    /// `SculkVeinBlock.getSameSpaceSpreader()` (`SculkVeinBlock`).
    fn sculk_vein_same_space() -> Spreader {
        Spreader {
            kind: MultifaceKind::SculkVein,
            vein_config: true,
            spread_types: &SAME_POSITION_SPREAD_ORDER,
        }
    }

    /// `SpreadConfig.hasFace` (`MultifaceSpreader`).
    fn has_face(self, state: BlockState, face: Direction) -> bool {
        multiface_has_face(state, face)
    }

    /// `SculkVeinSpreaderConfig.isOtherBlockValidAsSource`
    /// (`SculkVeinBlock`); the `DefaultSpreaderConfig` keeps the
    /// `false` default (`MultifaceSpreader`).
    #[inline(always)]
    fn is_other_block_valid_as_source(self, state: BlockState) -> bool {
        self.vein_config && state.block() != PATCH_LUT.sculk_vein_block
    }

    /// `SpreadConfig.canSpreadFrom` (`MultifaceSpreader`).
    #[inline(always)]
    fn can_spread_from(self, state: BlockState, face: Direction) -> bool {
        self.is_other_block_valid_as_source(state) || self.has_face(state, face)
    }

    /// `DefaultSpreaderConfig.stateCanBeReplaced` (`MultifaceSpreader`).
    #[inline(always)]
    fn default_state_can_be_replaced(self, existing_state: BlockState) -> bool {
        existing_state.is_air()
            || existing_state.block() == self.kind.block()
            || (existing_state.block() == PATCH_LUT.water_block
                && existing_state.physics().fluid_source)
    }

    /// `SpreadConfig.stateCanBeReplaced` — the `SculkVeinSpreaderConfig`
    /// override (`SculkVeinBlock`) or the default above.
    fn state_can_be_replaced(
        self,
        level: &dyn FeatureLevel,
        source_pos: BlockPos,
        placement_pos: BlockPos,
        placement_direction: Direction,
        existing_state: BlockState,
    ) -> bool {
        if !self.vein_config {
            return self.default_state_can_be_replaced(existing_state);
        }
        let lut = &*PATCH_LUT;
        let against_block = level.get_block_state(placement_pos.relative(placement_direction)).block();
        if against_block == lut.sculk_block
            || against_block == lut.sculk_catalyst_block
            || against_block == lut.moving_piston_block
        {
            return false;
        }
        if dist_manhattan(source_pos, placement_pos) == 2 {
            let neighbour_pos = source_pos.relative(placement_direction.opposite());
            let neighbour_state = level.get_block_state(neighbour_pos);
            if blocks::is_face_sturdy(neighbour_state, placement_direction) {
                return false;
            }
        }
        let fluid_state = blocks::fluid_state_of(existing_state);
        if !fluid_state.is_empty() && !fluid_state.is_water() {
            return false;
        }
        if mc_data::tags::bitset_contains(lut.fire_bits, existing_state.block().0) {
            return false;
        }
        existing_state.physics().replaceable || self.default_state_can_be_replaced(existing_state)
    }

    /// `DefaultSpreaderConfig.canSpreadInto` (`MultifaceSpreader`).
    fn can_spread_into(
        self,
        level: &dyn FeatureLevel,
        source_pos: BlockPos,
        spread_pos: SpreadPos,
    ) -> bool {
        let existing_state = level.get_block_state(spread_pos.pos);
        self.state_can_be_replaced(
            level,
            source_pos,
            spread_pos.pos,
            spread_pos.face,
            existing_state,
        ) && multiface_valid_state_for_placement(
            level,
            existing_state,
            spread_pos.pos,
            spread_pos.face,
            self.kind,
        )
    }

    /// `SpreadConfig.placeBlock` (`MultifaceSpreader`).
    fn place_block(
        self,
        level: &mut dyn FeatureLevel,
        spread_pos: SpreadPos,
        old_state: BlockState,
        post_process: bool,
    ) -> bool {
        let Some(spread_state) = multiface_state_for_placement(
            old_state,
            level,
            spread_pos.pos,
            spread_pos.face,
            self.kind,
        ) else {
            return false;
        };
        if post_process {
            // `level.getChunk(pos).markPosForPostprocessing(pos)`.
            level.mark_pos_for_post_processing(spread_pos.pos);
        }
        level.set_block(spread_pos.pos, spread_state, 2)
    }

    /// `MultifaceSpreader.getSpreadFromFaceTowardDirection`
    /// (`MultifaceSpreader`).
    fn get_spread_from_face_toward_direction(
        self,
        state: BlockState,
        level: &dyn FeatureLevel,
        pos: BlockPos,
        starting_face: Direction,
        spread_direction: Direction,
    ) -> Option<SpreadPos> {
        if spread_direction.axis() == starting_face.axis() {
            return None;
        }
        if !(self.is_other_block_valid_as_source(state)
            || (self.has_face(state, starting_face) && !self.has_face(state, spread_direction)))
        {
            return None;
        }
        for spread_type in self.spread_types {
            let spread_pos = spread_type.spread_pos(pos, spread_direction, starting_face);
            if self.can_spread_into(level, pos, spread_pos) {
                return Some(spread_pos);
            }
        }
        None
    }

    /// `MultifaceSpreader.spreadToFace` (`MultifaceSpreader`).
    fn spread_to_face(
        self,
        level: &mut dyn FeatureLevel,
        spread_pos: SpreadPos,
        post_process: bool,
    ) -> Option<SpreadPos> {
        let old_state = level.get_block_state(spread_pos.pos);
        if self.place_block(level, spread_pos, old_state, post_process) {
            Some(spread_pos)
        } else {
            None
        }
    }

    /// `MultifaceSpreader.spreadFromFaceTowardDirection`
    /// (`MultifaceSpreader`).
    fn spread_from_face_toward_direction(
        self,
        state: BlockState,
        level: &mut dyn FeatureLevel,
        pos: BlockPos,
        from_face: Direction,
        spread_direction: Direction,
        post_process: bool,
    ) -> Option<SpreadPos> {
        let spread_pos =
            self.get_spread_from_face_toward_direction(state, level, pos, from_face, spread_direction)?;
        self.spread_to_face(level, spread_pos, post_process)
    }

    /// `MultifaceSpreader.spreadFromFaceTowardRandomDirection`
    /// (`MultifaceSpreader`): the shuffled direction list is drawn
    /// up front, then walked until the first successful placement.
    fn spread_from_face_toward_random_direction(
        self,
        state: BlockState,
        level: &mut dyn FeatureLevel,
        pos: BlockPos,
        starting_face: Direction,
        random: &mut dyn Rng,
        post_process: bool,
    ) -> Option<SpreadPos> {
        for spread_direction in shuffled_directions(random) {
            if let Some(spread_pos) = self.spread_from_face_toward_direction(
                state,
                level,
                pos,
                starting_face,
                spread_direction,
                post_process,
            ) {
                return Some(spread_pos);
            }
        }
        None
    }

    /// `MultifaceSpreader.spreadAll` (`MultifaceSpreader`): every
    /// face in `Direction.values()` order, each toward all six directions.
    fn spread_all(
        self,
        state: BlockState,
        level: &mut dyn FeatureLevel,
        pos: BlockPos,
        post_process: bool,
    ) -> i64 {
        let mut count = 0i64;
        for face_direction in Direction::VALUES {
            if !self.can_spread_from(state, face_direction) {
                continue;
            }
            for spread_direction in Direction::VALUES {
                if self
                    .spread_from_face_toward_direction(
                        state,
                        level,
                        pos,
                        face_direction,
                        spread_direction,
                        post_process,
                    )
                    .is_some()
                {
                    count += 1;
                }
            }
        }
        count
    }
}

// ---------------------------------------------------------------------------
// `minecraft:multiface_growth`
// ---------------------------------------------------------------------------

/// `MultifaceGrowthConfiguration` (`MultifaceGrowthConfiguration`).
#[derive(Clone, Debug)]
pub struct MultifaceGrowthConfiguration {
    /// `placeBlock` — the config's required `block` field
    /// (`MultifaceGrowthConfiguration`; 26.2 dropped the glow-lichen
    /// default and validates the block is multiface-spreadeable).
    pub place_block: MultifaceKind,
    /// `searchRange` (default 10).
    pub search_range: i32,
    /// `canPlaceOnFloor`.
    pub can_place_on_floor: bool,
    /// `canPlaceOnCeiling`.
    pub can_place_on_ceiling: bool,
    /// `canPlaceOnWall`.
    pub can_place_on_wall: bool,
    /// `chanceOfSpreading` (default 0.5).
    pub chance_of_spreading: f32,
    /// `canBePlacedOn`.
    pub can_be_placed_on: BlockSet,
    /// `validDirections` built by the constructor
    /// (`MultifaceGrowthConfiguration`).
    pub valid_directions: Vec<Direction>,
}

impl MultifaceGrowthConfiguration {
    /// `MultifaceGrowthConfiguration.CODEC` (`MultifaceGrowthConfiguration`).
    pub fn parse(v: &Value) -> Self {
        let place_block =
            MultifaceKind::from_name(v["block"].as_str().expect("growth block missing"));
        let search_range = v["search_range"].as_i64().unwrap_or(10) as i32;
        let can_place_on_floor = v["can_place_on_floor"].as_bool().unwrap_or(false);
        let can_place_on_ceiling = v["can_place_on_ceiling"].as_bool().unwrap_or(false);
        let can_place_on_wall = v["can_place_on_wall"].as_bool().unwrap_or(false);
        let chance_of_spreading = v["chance_of_spreading"]
            .as_f64()
            .map(|f| f as f32)
            .unwrap_or(0.5);
        let can_be_placed_on = BlockSet::parse(&v["can_be_placed_on"]);

        let mut valid_directions = Vec::with_capacity(6);
        if can_place_on_ceiling {
            valid_directions.push(Direction::Up);
        }
        if can_place_on_floor {
            valid_directions.push(Direction::Down);
        }
        if can_place_on_wall {
            valid_directions.extend(HORIZONTAL_PLANE);
        }

        Self {
            place_block,
            search_range,
            can_place_on_floor,
            can_place_on_ceiling,
            can_place_on_wall,
            chance_of_spreading,
            can_be_placed_on,
            valid_directions,
        }
    }

    /// `MultifaceGrowthConfiguration.getShuffledDirections`
    /// (`MultifaceGrowthConfiguration`), stack-allocated to avoid heap churn.
    fn get_shuffled_directions_stack(&self, random: &mut dyn Rng) -> ([Direction; 6], usize) {
        let mut buf = [Direction::Down; 6];
        let len = self.valid_directions.len().min(6);
        buf[..len].copy_from_slice(&self.valid_directions[..len]);
        java_shuffle(&mut buf[..len], random);
        (buf, len)
    }

    /// `MultifaceGrowthConfiguration.getShuffledDirectionsExcept`
    /// (`MultifaceGrowthConfiguration`), stack-allocated to avoid heap churn.
    fn get_shuffled_directions_except_stack(
        &self,
        random: &mut dyn Rng,
        exclude_direction: Direction,
    ) -> ([Direction; 6], usize) {
        let mut buf = [Direction::Down; 6];
        let mut len = 0usize;
        for &direction in &self.valid_directions {
            if direction != exclude_direction && len < 6 {
                buf[len] = direction;
                len += 1;
            }
        }
        java_shuffle(&mut buf[..len], random);
        (buf, len)
    }
}

/// `MultifaceGrowthFeature.place` (`MultifaceGrowthFeature`).
pub fn place_multiface_growth(
    ctx: &mut FeaturePlaceContext,
    config: &MultifaceGrowthConfiguration,
) -> bool {
    let origin = ctx.origin;
    let origin_state = ctx.level.get_block_state(origin);
    if !is_air_or_water(origin_state) {
        return false;
    }

    let (search_buf, search_len) = config.get_shuffled_directions_stack(ctx.random);
    let search_directions = &search_buf[..search_len];
    if place_growth_if_possible(
        ctx,
        origin,
        origin_state,
        config,
        search_directions,
    ) {
        return true;
    }

    for &search_direction in search_directions {
        // `pos.setWithOffset(origin, searchDirection)` — vanilla resets `pos` to
        // `origin.relative(searchDirection)` on every iteration of `0..search_range`.
        // Because `place_growth_if_possible` consumes zero RNG and mutates nothing when
        // it returns `false`, checking once for `search_range > 0` is 100% bit-exact.
        let (place_buf, place_len) =
            config.get_shuffled_directions_except_stack(ctx.random, search_direction.opposite());
        if config.search_range > 0 {
            let pos = origin.relative(search_direction);
            let state = ctx.level.get_block_state(pos);
            if (is_air_or_water(state) || state.block() == config.place_block.block())
                && place_growth_if_possible(ctx, pos, state, config, &place_buf[..place_len])
            {
                return true;
            }
        }
    }

    false
}

/// `MultifaceGrowthFeature.placeGrowthIfPossible`
/// (`MultifaceGrowthFeature`).
fn place_growth_if_possible(
    ctx: &mut FeaturePlaceContext,
    pos: BlockPos,
    old_state: BlockState,
    config: &MultifaceGrowthConfiguration,
    placement_directions: &[Direction],
) -> bool {
    for placement_direction in placement_directions {
        let neighbour_pos = pos.relative(*placement_direction);
        let neighbour_state = ctx.level.get_block_state(neighbour_pos);
        if config.can_be_placed_on.matches_state(neighbour_state) {
            let Some(new_state) = multiface_state_for_placement(
                old_state,
                ctx.level,
                pos,
                *placement_direction,
                config.place_block,
            ) else {
                return false;
            };

            // `level.setBlock(pos, newState, 3)`.
            ctx.level.set_block(pos, new_state, 3);
            // `level.getChunk(pos).markPosForPostprocessing(pos)`.
            ctx.level.mark_pos_for_post_processing(pos);
            if ctx.random.next_float() < config.chance_of_spreading {
                Spreader::for_block(config.place_block)
                    .spread_from_face_toward_random_direction(
                        new_state,
                        ctx.level,
                        pos,
                        *placement_direction,
                        ctx.random,
                        true,
                    );
            }
            return true;
        }
    }

    false
}

/// `MultifaceGrowthFeature.isAirOrWater` (`MultifaceGrowthFeature`).
#[inline(always)]
fn is_air_or_water(state: BlockState) -> bool {
    if state.is_air() {
        return true;
    }
    static WATER: std::sync::LazyLock<Block> =
        std::sync::LazyLock::new(|| Block::from_name("minecraft:water").unwrap());
    state.block() == *WATER
}

// ---------------------------------------------------------------------------
// `SculkBehaviour` implementors (`SculkBlock`, `SculkVeinBlock`, default)
// ---------------------------------------------------------------------------

/// The `SculkBehaviour` implementations reachable from a sculk patch: only
/// `SculkBlock` and `SculkVeinBlock` implement the interface
/// (`SculkBlock`, `SculkVeinBlock`); every other block uses
/// `SculkBehaviour.DEFAULT` (`SculkBehaviour`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SculkBehaviour {
    Default,
    Sculk,
    SculkVein,
}

#[inline(always)]
fn sculk_behaviour_of(state: BlockState) -> SculkBehaviour {
    let lut = &*PATCH_LUT;
    let blk = state.block();
    if blk == lut.sculk_block {
        SculkBehaviour::Sculk
    } else if blk == lut.sculk_vein_block {
        SculkBehaviour::SculkVein
    } else {
        SculkBehaviour::Default
    }
}

/// `SculkBehaviour.DEFAULT.canChangeBlockStateOnSpread` —
/// `true` except for `SculkBlock` (`SculkBlock`).
fn sculk_can_change_block_state_on_spread(behaviour: SculkBehaviour) -> bool {
    behaviour != SculkBehaviour::Sculk
}

/// `SculkBehaviour.getSculkSpreadDelay` (`SculkBehaviour`) — never
/// overridden, so every behaviour returns 1.
fn sculk_spread_delay(_behaviour: SculkBehaviour) -> i32 {
    1
}

/// `SculkBehaviour.updateDecayDelay` (`SculkBehaviour` default
/// `1`; the `DEFAULT` override at `SculkBehaviour` decrements).
fn sculk_update_decay_delay(behaviour: SculkBehaviour, age: i32) -> i32 {
    if behaviour == SculkBehaviour::Default {
        (age - 1).max(0)
    } else {
        1
    }
}

/// `SculkVeinBlock.regrow` (`SculkVeinBlock`).
fn sculk_vein_regrow(
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    existing: BlockState,
    faces_mask: u8,
) -> bool {
    let mut placed_mask = 0u8;
    for (di, &face) in Direction::VALUES.iter().enumerate() {
        if (faces_mask & (1u8 << di)) == 0 {
            continue;
        }
        let neighbour_pos = pos.relative(face);
        let neighbour_state = level.get_block_state(neighbour_pos);
        if can_attach_to_face(neighbour_state, face) {
            placed_mask |= 1u8 << di;
        }
    }
    if placed_mask == 0 {
        return false;
    }
    let wl = if !blocks::fluid_state_of(existing).is_empty() { 0x40 } else { 0 };
    let new_state = PATCH_LUT.sculk_vein_states[(wl | placed_mask) as usize];
    // `level.setBlock(pos, newState, 3)`.
    level.set_block(pos, new_state, 3);
    true
}

/// `SculkVeinBlock.hasSubstrateAccess` (`SculkVeinBlock`).
#[inline]
fn sculk_vein_has_substrate_access(level: &dyn FeatureLevel, state: BlockState, pos: BlockPos) -> bool {
    let lut = &*PATCH_LUT;
    if state.block() != lut.sculk_vein_block {
        return false;
    }
    let mask = lut.multiface_bits[state.0 as usize] & 0x3F;
    for (di, &direction) in Direction::VALUES.iter().enumerate() {
        if (mask & (1u8 << di)) != 0
            && mc_data::tags::bitset_contains(
                lut.sculk_replaceable,
                level.get_block_state(pos.relative(direction)).block().0,
            )
        {
            return true;
        }
    }
    false
}

/// `SculkBehaviour.DEFAULT.attemptSpreadVein` (`SculkBehaviour`).
fn sculk_default_attempt_spread_vein(
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
    facings: Option<u8>,
    post_process: bool,
) -> bool {
    match facings {
        // `facings == null` → the same-space spreader (`SAME_POSITION` only).
        None => Spreader::sculk_vein_same_space()
            .spread_all(level.get_block_state(pos), level, pos, post_process)
            > 0,
        Some(faces) if faces != 0 => {
            if !state.is_air() && !blocks::fluid_state_of(state).is_water() {
                false
            } else {
                sculk_vein_regrow(level, pos, state, faces)
            }
        }
        // `facings` empty → the interface default
        // (`SculkBehaviour`): the sculk vein `getSpreader()`.
        Some(_) => Spreader::sculk_vein().spread_all(state, level, pos, post_process) > 0,
    }
}

/// `SculkBlock.attemptUseCharge` (`SculkBlock`).
fn sculk_block_attempt_use_charge(
    cursor: &ChargeCursor,
    level: &mut dyn FeatureLevel,
    origin_pos: BlockPos,
    random: &mut dyn Rng,
    spreader: &SculkSpreader,
    _spread_vein: bool,
) -> i32 {
    let charge = cursor.charge;
    if charge != 0 && random.next_int_bound(spreader.charge_decay_rate) == 0 {
        let charge_pos = cursor.pos;
        let is_close_to_catalyst = closer_than(
            charge_pos,
            origin_pos,
            spreader.no_growth_radius as f64,
        );
        if !is_close_to_catalyst && sculk_block_can_place_growth(level, charge_pos) {
            let growth_spawn_cost = spreader.growth_spawn_cost;
            if random.next_int_bound(growth_spawn_cost) < charge {
                let growth_placement = charge_pos.above(1);
                let growth_state = sculk_block_random_growth_state(
                    level,
                    growth_placement,
                    random,
                    spreader.is_world_generation,
                );
                // `level.setBlock(growthPlacement, growthState, 3)`.
                level.set_block(growth_placement, growth_state, 3);
                // `WorldGenRegion.setBlock`'s `hasBlockEntity` arm: the
                // sensor/shrieker gets its block-entity compound in the same
                // write, so the live chunk registers the shrieker's vibration
                // listener (warden warnings) on load. Materialise it here for
                // levels whose `set_block` does not create the skeleton.
                let _ = level.block_entity_nbt_mut(growth_placement);
            }
            (charge - growth_spawn_cost).max(0)
        } else if random.next_int_bound(spreader.additional_decay_rate) != 0 {
            charge
        } else {
            charge
                - if is_close_to_catalyst {
                    1
                } else {
                    sculk_block_decay_penalty(spreader, charge_pos, origin_pos, charge)
                }
        }
    } else {
        charge
    }
}

/// `SculkBlock.getDecayPenalty` (`SculkBlock`).
fn sculk_block_decay_penalty(
    spreader: &SculkSpreader,
    pos: BlockPos,
    origin_pos: BlockPos,
    charge: i32,
) -> i32 {
    let no_growth_radius = spreader.no_growth_radius;
    // `Mth.square((float) Math.sqrt(pos.distSqr(originPos)) - noGrowthRadius)`.
    let outer_distance = libm::sqrt(dist_sqr(pos, origin_pos)) as f32 - no_growth_radius as f32;
    let outer_distance_squared = outer_distance * outer_distance;
    let max_reach_squared = crate::mth::square_i32(24 - no_growth_radius) as f32;
    let distance_factor = (outer_distance_squared / max_reach_squared).min(1.0f32);
    (((charge as f32) * distance_factor * 0.5f32) as i32).max(1)
}

/// `SculkBlock.getRandomGrowthState` (`SculkBlock`).
fn sculk_block_random_growth_state(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    random: &mut dyn Rng,
    is_world_gen: bool,
) -> BlockState {
    let lut = &*PATCH_LUT;
    let wl = usize::from(!level.get_fluid_state(pos).is_empty());
    if random.next_int_bound(11) == 0 {
        if is_world_gen {
            lut.sculk_shrieker_wg[wl]
        } else {
            lut.sculk_shrieker_nowg[wl]
        }
    } else if wl != 0 {
        lut.sculk_sensor_waterlogged
    } else {
        lut.sculk_sensor_default
    }
}

/// `SculkBlock.canPlaceGrowth` (`SculkBlock`).
fn sculk_block_can_place_growth(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let lut = &*PATCH_LUT;
    let state_above = level.get_block_state(pos.above(1));
    if state_above.is_air()
        || (state_above.block() == lut.water_block
            && blocks::fluid_state_of(state_above).is_water())
    {
        let mut growth_count = 0;
        let sensor = lut.sculk_sensor_block;
        let shrieker = lut.sculk_shrieker_block;
        // `BlockPos.betweenClosed(pos.offset(-4, 0, -4), pos.offset(4, 2, 4))`.
        for z in pos.z - 4..=pos.z + 4 {
            for y in pos.y..=pos.y + 2 {
                for x in pos.x - 4..=pos.x + 4 {
                    let blk = level.get_block_state(BlockPos::new(x, y, z)).block();
                    if blk == sensor || blk == shrieker {
                        growth_count += 1;
                        if growth_count > 2 {
                            return false;
                        }
                    }
                }
            }
        }
        true
    } else {
        false
    }
}

/// `SculkVeinBlock.attemptUseCharge` (`SculkVeinBlock`).
fn sculk_vein_attempt_use_charge(
    cursor: &ChargeCursor,
    level: &mut dyn FeatureLevel,
    _origin_pos: BlockPos,
    random: &mut dyn Rng,
    spreader: &SculkSpreader,
    spread_veins: bool,
) -> i32 {
    if spread_veins && sculk_vein_attempt_place_sculk(level, cursor.pos, random, spreader) {
        cursor.charge - 1
    } else if random.next_int_bound(spreader.charge_decay_rate) == 0 {
        crate::mth::floor_f32(cursor.charge as f32 * 0.5f32)
    } else {
        cursor.charge
    }
}

/// `SculkVeinBlock.attemptPlaceSculk` (`SculkVeinBlock`).
fn sculk_vein_attempt_place_sculk(
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    random: &mut dyn Rng,
    spreader: &SculkSpreader,
) -> bool {
    let lut = &*PATCH_LUT;
    let state = level.get_block_state(pos);
    let mask = lut.multiface_bits[state.0 as usize];
    for support in shuffled_directions(random) {
        if (mask & (1u8 << dir_bit_index(support))) == 0 {
            continue;
        }
        let support_pos = pos.relative(support);
        let support_state = level.get_block_state(support_pos);
        if mc_data::tags::bitset_contains(spreader.replaceable_bits, support_state.block().0) {
            let default_sculk = lut.sculk_default;
            level.set_block(support_pos, default_sculk, 3);
            // `Block.pushEntitiesUp` — a no-op during world generation.
            Spreader::sculk_vein().spread_all(
                default_sculk,
                level,
                support_pos,
                spreader.is_world_generation,
            );
            let skip = support.opposite();
            for vein_blocks in Direction::VALUES {
                if vein_blocks != skip {
                    let vein_pos = support_pos.relative(vein_blocks);
                    let possible_vein_block = level.get_block_state(vein_pos);
                    if possible_vein_block.block() == lut.sculk_vein_block {
                        sculk_vein_on_discharged(level, possible_vein_block, vein_pos, random);
                    }
                }
            }
            return true;
        }
    }
    false
}

/// `SculkVeinBlock.onDischarged` (`SculkVeinBlock`).
fn sculk_vein_on_discharged(
    level: &mut dyn FeatureLevel,
    state: BlockState,
    pos: BlockPos,
    _random: &mut dyn Rng,
) {
    let lut = &*PATCH_LUT;
    if state.block() != lut.sculk_vein_block {
        return;
    }
    let raw_bits = lut.multiface_bits[state.0 as usize];
    let mut face_bits = raw_bits & 0x3F;
    for (di, &direction) in Direction::VALUES.iter().enumerate() {
        let bit = 1u8 << di;
        if (face_bits & bit) != 0
            && level.get_block_state(pos.relative(direction)).block() == lut.sculk_block
        {
            face_bits &= !bit;
        }
    }
    let out_state = if face_bits == 0 {
        if level.get_fluid_state(pos).is_empty() {
            lut.air_default
        } else {
            lut.water_default
        }
    } else {
        lut.sculk_vein_states[((raw_bits & 0x40) | face_bits) as usize]
    };
    level.set_block(pos, out_state, 3);
}

/// `SculkBehaviour.attemptSpreadVein` dispatch
/// (`SculkSpreader.ChargeCursor.update`, `SculkSpreader`).
fn sculk_attempt_spread_vein(
    behaviour: SculkBehaviour,
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
    facings: Option<u8>,
    post_process: bool,
) -> bool {
    match behaviour {
        // `SculkBehaviour.DEFAULT` is the only override of `attemptSpreadVein`
        // (`SculkBehaviour`).
        SculkBehaviour::Default => {
            sculk_default_attempt_spread_vein(level, pos, state, facings, post_process)
        }
        // `SculkBlock` and `SculkVeinBlock` keep the interface default
        // (`SculkBehaviour`): spread through the sculk vein
        // `getSpreader()`.
        SculkBehaviour::Sculk | SculkBehaviour::SculkVein => {
            Spreader::sculk_vein().spread_all(state, level, pos, post_process) > 0
        }
    }
}

/// `SculkBehaviour.attemptUseCharge` dispatch.
fn sculk_attempt_use_charge(
    behaviour: SculkBehaviour,
    cursor: &ChargeCursor,
    level: &mut dyn FeatureLevel,
    origin_pos: BlockPos,
    random: &mut dyn Rng,
    spreader: &SculkSpreader,
    spread_veins: bool,
) -> i32 {
    match behaviour {
        SculkBehaviour::Default => {
            if cursor.decay_delay > 0 {
                cursor.charge
            } else {
                0
            }
        }
        SculkBehaviour::Sculk => {
            sculk_block_attempt_use_charge(cursor, level, origin_pos, random, spreader, spread_veins)
        }
        SculkBehaviour::SculkVein => {
            sculk_vein_attempt_use_charge(cursor, level, origin_pos, random, spreader, spread_veins)
        }
    }
}

/// `SculkBehaviour.onDischarged` dispatch — only `SculkVeinBlock` overrides
/// it (`SculkVeinBlock`).
fn sculk_on_discharged(
    behaviour: SculkBehaviour,
    level: &mut dyn FeatureLevel,
    state: BlockState,
    pos: BlockPos,
    random: &mut dyn Rng,
) {
    if behaviour == SculkBehaviour::SculkVein {
        sculk_vein_on_discharged(level, state, pos, random);
    }
}

// ---------------------------------------------------------------------------
// `SculkSpreader` (`world/level/block/SculkSpreader`)
// ---------------------------------------------------------------------------

/// `ChargeCursor.NON_CORNER_NEIGHBOURS` (`SculkSpreader`) in
/// `BlockPos.betweenClosed` order (z outer, y middle, x inner).
const NON_CORNER_NEIGHBOURS: [(i32, i32, i32); 18] = [
    (0, -1, -1),
    (-1, 0, -1),
    (0, 0, -1),
    (1, 0, -1),
    (0, 1, -1),
    (-1, -1, 0),
    (0, -1, 0),
    (1, -1, 0),
    (-1, 0, 0),
    (1, 0, 0),
    (-1, 1, 0),
    (0, 1, 0),
    (1, 1, 0),
    (0, -1, 1),
    (-1, 0, 1),
    (0, 0, 1),
    (1, 0, 1),
    (0, 1, 1),
];

/// `SculkSpreader.ChargeCursor` (`SculkSpreader`).
#[derive(Clone, Debug)]
struct ChargeCursor {
    pos: BlockPos,
    charge: i32,
    update_delay: i32,
    decay_delay: i32,
    /// `@Nullable Set<Direction> facings` packed as 6-bit mask in `Direction::VALUES` order.
    facings: Option<u8>,
}

impl ChargeCursor {
    /// `new ChargeCursor(pos, charge)` = `(pos, charge, 1, 0, Optional.empty())`
    /// (`SculkSpreader`).
    fn new(pos: BlockPos, charge: i32) -> ChargeCursor {
        ChargeCursor {
            pos,
            charge,
            update_delay: 0,
            decay_delay: 1,
            facings: None,
        }
    }

    /// `ChargeCursor.isPosUnreasonable` (`SculkSpreader`).
    fn is_pos_unreasonable(&self, origin_pos: BlockPos) -> bool {
        (self.pos.x - origin_pos.x)
            .abs()
            .max((self.pos.y - origin_pos.y).abs())
            .max((self.pos.z - origin_pos.z).abs())
            > 1024
    }

    /// `ChargeCursor.mergeWith` (`SculkSpreader`).
    fn merge_with(&mut self, other: &mut ChargeCursor) {
        self.charge += other.charge;
        other.charge = 0;
        self.update_delay = self.update_delay.min(other.update_delay);
    }

    /// `ChargeCursor.update` (`SculkSpreader`). `shouldUpdate`
    /// (`SculkSpreader`) is `charge > 0` for the world-generation
    /// spreader.
    fn update(
        &mut self,
        level: &mut dyn FeatureLevel,
        origin_pos: BlockPos,
        random: &mut dyn Rng,
        spreader: &SculkSpreader,
        spread_veins: bool,
    ) {
        if self.charge <= 0 {
            return;
        }
        if self.update_delay > 0 {
            self.update_delay -= 1;
            return;
        }

        let mut current_state = level.get_block_state(self.pos);
        let mut behaviour = sculk_behaviour_of(current_state);
        if spread_veins
            && sculk_attempt_spread_vein(
                behaviour,
                level,
                self.pos,
                current_state,
                self.facings,
                spreader.is_world_generation,
            )
        {
            if sculk_can_change_block_state_on_spread(behaviour) {
                current_state = level.get_block_state(self.pos);
                behaviour = sculk_behaviour_of(current_state);
            }
            // `level.playSound(SoundEvents.SCULK_BLOCK_SPREAD)` — no worldgen hook.
        }

        let charge = sculk_attempt_use_charge(
            behaviour,
            self,
            level,
            origin_pos,
            random,
            spreader,
            spread_veins,
        );
        self.charge = charge;
        if charge <= 0 {
            sculk_on_discharged(behaviour, level, current_state, self.pos, random);
        } else {
            // `ChargeCursor.update` (26.3, SculkSpreader): a worldgen cursor that finds no
            // movement position is discharged and stops; the 26.2 15-block check is now part of
            // `getValidMovementPos`'s `canMoveToPos`.
            match sculk_valid_movement_pos(level, self.pos, origin_pos, spreader.is_world_generation, random) {
                Some(transfer_pos) => {
                    sculk_on_discharged(behaviour, level, current_state, self.pos, random);
                    self.pos = transfer_pos;
                    current_state = level.get_block_state(transfer_pos);
                }
                None if spreader.is_world_generation => {
                    sculk_on_discharged(behaviour, level, current_state, self.pos, random);
                    self.charge = 0;
                    return;
                }
                None => {}
            }

            if sculk_behaviour_of(current_state) != SculkBehaviour::Default {
                self.facings = Some(multiface_available_faces_mask(current_state));
            }

            self.decay_delay = sculk_update_decay_delay(behaviour, self.decay_delay);
            self.update_delay = sculk_spread_delay(behaviour);
        }
    }
}

/// `ChargeCursor.getValidMovementPos` (`SculkSpreader`, 26.3). A worldgen spreader only
/// moves to a neighbour within 12 blocks of its origin in x and z (`canMoveToPos`, the square
/// distance at most 144), checked before the neighbour is read.
fn sculk_valid_movement_pos(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    origin: BlockPos,
    is_world_generation: bool,
    random: &mut dyn Rng,
) -> Option<BlockPos> {
    let mut sculk_position = pos;
    let mut offsets = NON_CORNER_NEIGHBOURS;
    java_shuffle(&mut offsets, random);
    for (dx, dy, dz) in offsets {
        let neighbour = pos.offset(dx, dy, dz);
        if is_world_generation {
            let dx = origin.x - neighbour.x;
            let dz = origin.z - neighbour.z;
            if dx * dx + dz * dz > 144 {
                continue;
            }
        }
        let transferee = level.get_block_state(neighbour);
        if sculk_behaviour_of(transferee) != SculkBehaviour::Default
            && is_movement_unobstructed(level, pos, neighbour)
        {
            sculk_position = neighbour;
            if sculk_vein_has_substrate_access(level, transferee, neighbour) {
                break;
            }
        }
    }
    if sculk_position == pos {
        None
    } else {
        Some(sculk_position)
    }
}

/// `ChargeCursor.isMovementUnobstructed` (`SculkSpreader`).
fn is_movement_unobstructed(level: &dyn FeatureLevel, from: BlockPos, to: BlockPos) -> bool {
    if dist_manhattan(from, to) == 1 {
        return true;
    }
    let delta_x = to.x - from.x;
    let delta_y = to.y - from.y;
    let delta_z = to.z - from.z;
    let direction_x = Direction::get(Axis::X, delta_x >= 0);
    let direction_y = Direction::get(Axis::Y, delta_y >= 0);
    let direction_z = Direction::get(Axis::Z, delta_z >= 0);
    if delta_x == 0 {
        is_unobstructed(level, from, direction_y) || is_unobstructed(level, from, direction_z)
    } else if delta_y == 0 {
        is_unobstructed(level, from, direction_x) || is_unobstructed(level, from, direction_z)
    } else {
        is_unobstructed(level, from, direction_x) || is_unobstructed(level, from, direction_y)
    }
}

/// `ChargeCursor.isUnobstructed` (`SculkSpreader`).
fn is_unobstructed(level: &dyn FeatureLevel, from: BlockPos, direction: Direction) -> bool {
    let test_pos = from.relative(direction);
    !blocks::is_face_sturdy(level.get_block_state(test_pos), direction.opposite())
}

/// `SculkSpreader` (`SculkSpreader`), always the world-generation
/// configuration (`createWorldGenSpreader`, `SculkSpreader`).
struct SculkSpreader {
    is_world_generation: bool,
    replaceable_bits: &'static [u64],
    growth_spawn_cost: i32,
    no_growth_radius: i32,
    charge_decay_rate: i32,
    additional_decay_rate: i32,
    cursors: Vec<ChargeCursor>,
}

impl SculkSpreader {
    /// `SculkSpreader.createWorldGenSpreader` (`SculkSpreader`):
    /// `(true, BlockTags.SCULK_REPLACEABLE_WORLD_GEN, 50, 1, 5, 10)`.
    fn world_gen() -> SculkSpreader {
        SculkSpreader {
            is_world_generation: true,
            replaceable_bits: PATCH_LUT.sculk_replaceable_wg,
            growth_spawn_cost: 50,
            no_growth_radius: 1,
            charge_decay_rate: 5,
            additional_decay_rate: 10,
            cursors: Vec::new(),
        }
    }

    /// `SculkSpreader.addCursors` (`SculkSpreader`).
    fn add_cursors(&mut self, start_pos: BlockPos, mut charge: i32) {
        while charge > 0 {
            let current_charge = charge.min(1000);
            self.add_cursor(ChargeCursor::new(start_pos, current_charge));
            charge -= current_charge;
        }
    }

    /// `SculkSpreader.addCursor` (`SculkSpreader`).
    fn add_cursor(&mut self, cursor: ChargeCursor) {
        if self.cursors.len() < 32 {
            self.cursors.push(cursor);
        }
    }

    /// `SculkSpreader.clear` (`SculkSpreader`).
    fn clear(&mut self) {
        self.cursors.clear();
    }

    /// `SculkSpreader.updateCursors` (`SculkSpreader`). The
    /// level events (`3006`) and the charge/facing maps only feed client
    /// particles, so the retained cursor list is what matters here.
    fn update_cursors(
        &mut self,
        level: &mut dyn FeatureLevel,
        origin_pos: BlockPos,
        random: &mut dyn Rng,
        spread_veins: bool,
    ) {
        if self.cursors.is_empty() {
            return;
        }

        let mut processed_cursors: Vec<ChargeCursor> = Vec::new();
        // `mergeableCursors` (HashMap<BlockPos, ChargeCursor>) reduced to
        // `pos -> index in processed_cursors`; only the merge branch of the
        // non-worldgen spreader reads it for real.
        let mut mergeable_cursors: Vec<(BlockPos, usize)> = Vec::new();

        for mut cursor in std::mem::take(&mut self.cursors) {
            if cursor.is_pos_unreasonable(origin_pos) {
                continue;
            }
            cursor.update(level, origin_pos, random, self, spread_veins);
            if cursor.charge <= 0 {
                // `level.levelEvent(3006, cursor.getPos(), 0)` — particles only.
                continue;
            }
            let pos = cursor.pos;
            let existing = mergeable_cursors.iter().position(|(p, _)| *p == pos);
            match existing {
                None => {
                    mergeable_cursors.push((pos, processed_cursors.len()));
                    processed_cursors.push(cursor);
                }
                Some(slot) => {
                    let existing_index = mergeable_cursors[slot].1;
                    if !self.is_world_generation
                        && cursor.charge + processed_cursors[existing_index].charge <= 1000
                    {
                        let (merged, other) = (
                            &mut processed_cursors[existing_index],
                            &mut cursor,
                        );
                        merged.merge_with(other);
                    } else {
                        if cursor.charge < processed_cursors[existing_index].charge {
                            mergeable_cursors[slot] = (pos, processed_cursors.len());
                        }
                        processed_cursors.push(cursor);
                    }
                }
            }
        }

        self.cursors = processed_cursors;
    }
}

// ---------------------------------------------------------------------------
// `minecraft:sculk_patch`
// ---------------------------------------------------------------------------

/// `SculkPatchConfiguration` (`SculkPatchConfiguration`).
#[derive(Clone, Debug)]
pub struct SculkPatchConfiguration {
    /// `charge_count`.
    pub charge_count: i32,
    /// `amount_per_charge`.
    pub amount_per_charge: i32,
    /// `spread_attempts`.
    pub spread_attempts: i32,
    /// `growth_rounds`.
    pub growth_rounds: i32,
    /// `spread_rounds`.
    pub spread_rounds: i32,
}

impl SculkPatchConfiguration {
    /// `SculkPatchFeature.CODEC` (`SculkPatchFeature`): 26.3 dropped
    /// `extra_rare_growths` and `catalyst_chance` from the record, so they are
    /// only read from the older documents.
    pub fn parse(v: &Value) -> Self {
        Self {
            charge_count: v["charge_count"].as_i64().unwrap() as i32,
            amount_per_charge: v["amount_per_charge"].as_i64().unwrap() as i32,
            spread_attempts: v["spread_attempts"].as_i64().unwrap() as i32,
            growth_rounds: v["growth_rounds"].as_i64().unwrap() as i32,
            spread_rounds: v["spread_rounds"].as_i64().unwrap() as i32,
        }
    }
}

/// `SculkPatchFeature.place` (`SculkPatchFeature`).
pub fn place_sculk_patch(ctx: &mut FeaturePlaceContext, config: &SculkPatchConfiguration) -> bool {
    let origin = ctx.origin;
    if !can_spread_from(ctx.level, origin) {
        return false;
    }

    let mut spreader = SculkSpreader::world_gen();
    let total_rounds = config.spread_rounds + config.growth_rounds;

    for round in 0..total_rounds {
        for _ in 0..config.charge_count {
            spreader.add_cursors(origin, config.amount_per_charge);
        }
        let spread_veins = round < config.spread_rounds;
        for _ in 0..config.spread_attempts {
            spreader.update_cursors(ctx.level, origin, ctx.random, spread_veins);
        }
        spreader.clear();
    }

    true
}

/// `SculkPatchFeature.canSpreadFrom` (`SculkPatchFeature`).
fn can_spread_from(level: &dyn FeatureLevel, origin: BlockPos) -> bool {
    let start = level.get_block_state(origin);
    if sculk_behaviour_of(start) != SculkBehaviour::Default {
        return true;
    }
    if !start.is_air()
        && (start.block() != PATCH_LUT.water_block || !start.physics().fluid_source)
    {
        return false;
    }
    Direction::VALUES
        .iter()
        .any(|dir| level.get_block_state(origin.relative(*dir)).physics().is_collision_shape_full_block)
}

// ---------------------------------------------------------------------------
// `minecraft:underwater_magma`
// ---------------------------------------------------------------------------

/// `UnderwaterMagmaConfiguration` (`UnderwaterMagmaConfiguration`).
#[derive(Clone, Debug)]
pub struct UnderwaterMagmaConfiguration {
    /// `floor_search_range`.
    pub floor_search_range: i32,
    /// `placement_radius_around_floor`.
    pub placement_radius_around_floor: i32,
    /// `placement_probability_per_valid_position`.
    pub placement_probability_per_valid_position: f32,
}

impl UnderwaterMagmaConfiguration {
    /// `UnderwaterMagmaConfiguration.CODEC` (`UnderwaterMagmaConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            floor_search_range: v["floor_search_range"].as_i64().unwrap() as i32,
            placement_radius_around_floor: v["placement_radius_around_floor"].as_i64().unwrap()
                as i32,
            placement_probability_per_valid_position: v["placement_probability_per_valid_position"]
                .as_f64()
                .unwrap() as f32,
        }
    }
}

/// `UnderwaterMagmaFeature.place` (`UnderwaterMagmaFeature`).
pub fn place_underwater_magma(
    ctx: &mut FeaturePlaceContext,
    config: &UnderwaterMagmaConfiguration,
) -> bool {
    let origin = ctx.origin;
    let Some(floor_y) = get_floor_y(ctx.level, origin, config) else {
        return false;
    };

    let floor_pos = origin.at_y(floor_y);
    let radius = config.placement_radius_around_floor;
    // `BoundingBox.fromCorners(floorPos.subtract(radius), floorPos.offset(radius))`
    // then `BlockPos.betweenClosedStream` (z outer, y middle, x inner).
    let mut placed = 0i32;
    for z in floor_pos.z - radius..=floor_pos.z + radius {
        for y in floor_pos.y - radius..=floor_pos.y + radius {
            for x in floor_pos.x - radius..=floor_pos.x + radius {
                let pos = BlockPos::new(x, y, z);
                if ctx.random.next_float() < config.placement_probability_per_valid_position
                    && is_valid_magma_placement(ctx.level, pos)
                {
                    // `level.setBlock(pos, Blocks.MAGMA_BLOCK.defaultBlockState(), 2)`.
                    ctx.level.set_block(pos, PATCH_LUT.magma_default, 2);
                    placed += 1;
                }
            }
        }
    }
    placed > 0
}

/// `UnderwaterMagmaFeature.getFloorY` (`UnderwaterMagmaFeature`).
///
/// `Column.scan(level, origin, searchRange, state -> state.is(Blocks.WATER),
/// state -> !state.is(Blocks.WATER))` (`Column`) followed by
/// `Column.getFloor()` (`Column`), which returns the downward scan
/// result (`Column.create`, `Column`).
fn get_floor_y(
    level: &dyn FeatureLevel,
    origin: BlockPos,
    config: &UnderwaterMagmaConfiguration,
) -> Option<i32> {
    if level.get_block_state(origin).block() != PATCH_LUT.water_block {
        return None;
    }
    let nearest_empty_y = origin.y;
    // The upward scan only feeds `Column.getCeiling`, which the caller ignores;
    // it is still performed for fidelity (no RNG, no writes).
    let _ceiling = scan_water_column(level, origin, config.floor_search_range, nearest_empty_y, Direction::Up);
    scan_water_column(
        level,
        origin,
        config.floor_search_range,
        nearest_empty_y,
        Direction::Down,
    )
}

/// `Column.scanDirection` (`Column`).
fn scan_water_column(
    level: &dyn FeatureLevel,
    origin: BlockPos,
    search_range: i32,
    start_y: i32,
    direction: Direction,
) -> Option<i32> {
    let water = PATCH_LUT.water_block;
    let mut pos = origin.at_y(start_y);
    let mut i = 1;
    let mut blk = level.get_block_state(pos).block();
    while i < search_range && blk == water {
        pos = pos.relative(direction);
        i += 1;
        blk = level.get_block_state(pos).block();
    }
    if blk != water {
        Some(pos.y)
    } else {
        None
    }
}

/// `UnderwaterMagmaFeature.isValidPlacement` (`UnderwaterMagmaFeature`).
fn is_valid_magma_placement(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    if is_water_or_air(level.get_block_state(pos))
        || is_visible_from_outside(level.get_block_state(pos.below(1)), Direction::Up)
    {
        return false;
    }
    for neighbour_dir in HORIZONTAL_PLANE {
        if is_visible_from_outside(
            level.get_block_state(pos.relative(neighbour_dir)),
            neighbour_dir.opposite(),
        ) {
            return false;
        }
    }
    true
}

/// `UnderwaterMagmaFeature.isWaterOrAir` (`UnderwaterMagmaFeature`).
#[inline(always)]
fn is_water_or_air(state: BlockState) -> bool {
    state.is_air() || state.block() == PATCH_LUT.water_block
}

#[cfg(test)]
mod pos_set_order_tests {
    use super::*;

    /// `tests/fixtures/java-hashset-blockpos-order.txt`: each line `x,y,z ... | x,y,z ...` is the insertion order and
    /// the iteration order of a JDK 25 `HashSet<BlockPos>` (generated by `OrderPos`).
    #[test]
    fn pos_set_matches_jdk_hash_set_iteration() {
        let fixture = include_str!("../../tests/fixtures/java-hashset-blockpos-order.txt");
        let mut cases = 0;
        for line in fixture.lines() {
            let (input, expected) = line.split_once(" | ").expect("fixture line");
            let parse = |s: &str| -> Vec<BlockPos> {
                s.split(' ')
                    .filter(|t| !t.is_empty())
                    .map(|t| {
                        let mut it = t.split(',').map(|c| c.parse::<i32>().expect("coord"));
                        BlockPos::new(it.next().unwrap(), it.next().unwrap(), it.next().unwrap())
                    })
                    .collect()
            };
            let mut set = PosSet::default();
            for pos in parse(input) {
                set.add(pos);
            }
            let got: Vec<BlockPos> = set.iter().copied().collect();
            assert_eq!(got, parse(expected), "case {cases}: {input}");
            cases += 1;
        }
        assert_eq!(cases, 80);
    }
}
