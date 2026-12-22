//! `feature/{SeagrassFeature,KelpFeature,CoralFeature,CoralTreeFeature,
//! CoralMushroomFeature,CoralClawFeature,SeaPickleFeature} Java` +
//! `configurations/{ProbabilityFeatureConfiguration,CountConfiguration}`.
//!
//! The `mayPlaceOn`/`canSurvive` overrides these features lean on
//! (`SeagrassBlock`/`TallSeagrassBlock.mayPlaceOn`, `GrowingPlantBlock.canSurvive`
//! for kelp, `SeaPickleBlock.mayPlaceOn`) are ported locally because
//! `crate::feature::blocks::can_survive` only covers the
//! `would_survive`-predicate blocks (saplings / mangrove propagule).

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{self, FluidState, HeightmapType};
use crate::feature::providers::IntProvider;
use crate::feature::config::PlacedRef;
use crate::feature::{Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng};

// ---------------------------------------------------------------------------
// Configurations
// ---------------------------------------------------------------------------

/// `ProbabilityFeatureConfiguration` (`ProbabilityFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct ProbabilityFeatureConfiguration {
    /// `Codec.floatRange(0.0F, 1.0F)` — kept `f32` so the
    /// `random.nextDouble() < probability` comparison widens exactly like the
    /// Java `double < float` promotion.
    pub probability: f32,
}

impl ProbabilityFeatureConfiguration {
    /// `ProbabilityFeatureConfiguration.CODEC`
    /// (`ProbabilityFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            probability: v["probability"].as_f64().expect("probability") as f32,
        }
    }
}

/// `CountConfiguration` (`CountConfiguration`).
#[derive(Clone, Debug)]
pub struct CountConfiguration {
    /// `IntProviders.codec(0, 256).fieldOf("count")` (`CountConfiguration`).
    pub count: IntProvider,
}

impl CountConfiguration {
    /// `CountConfiguration.CODEC` (`CountConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            count: IntProvider::parse(&v["count"]),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared block / shape helpers
// ---------------------------------------------------------------------------

/// `BlockState.is(Blocks.WATER)` (`CoralFeature`, `KelpFeature`,
/// `SeagrassFeature`, `SeaPickleFeature`).
#[inline]
fn is_water(state: BlockState) -> bool {
    blocks::is_block(state, "minecraft:water")
}

/// `FluidState.isFull()` = `getAmount() == 8` (`FluidState`,
/// `AMOUNT_FULL` at `FluidState`). The extracted `fluid_amount` column
/// is exactly `getFluidState().getAmount()` (`WaterFluid`).
#[inline]
fn fluid_is_full(state: BlockState) -> bool {
    FluidState::amount_of(state) == 8
}

/// `VoxelShape.getFaceShape(Direction.UP).isEmpty()` for a collision-shape AABB
/// union (`VoxelShape`): `calculateFace` slices the shape at its
/// topmost Y cell, so the face is non-empty exactly when some collision box
/// reaches `y = 1.0` (`isCubeLikeAlong`, `VoxelShape`, is the
/// full-height special case of the same rule).
fn up_face_nonempty(state: BlockState) -> bool {
    state
        .collision_shape()
        .iter()
        .any(|b| (b.max_y - 1.0).abs() <= 1.0e-7)
}

/// `random.nextInt(8) - random.nextInt(8)` (`SeagrassFeature`,
/// `SeaPickleFeature`).
#[inline]
fn rand_offset_8(random: &mut dyn Rng) -> i32 {
    random.next_int_bound(8) - random.next_int_bound(8)
}

/// `Direction.getClockWise` (`Direction`).
fn clock_wise(dir: Direction) -> Direction {
    match dir {
        Direction::North => Direction::East,
        Direction::South => Direction::West,
        Direction::West => Direction::North,
        Direction::East => Direction::South,
        other => panic!("Unable to get Y-rotated facing of {other:?}"),
    }
}

/// `Direction.getCounterClockWise` (`Direction`).
fn counter_clock_wise(dir: Direction) -> Direction {
    match dir {
        Direction::North => Direction::West,
        Direction::South => Direction::East,
        Direction::West => Direction::South,
        Direction::East => Direction::North,
        other => panic!("Unable to get CCW facing of {other:?}"),
    }
}

/// `Util.shuffle` (`Util`) — Fisher-Yates from the tail, one
/// `nextInt(i)` per `i = size..=2`.
fn shuffle<T>(list: &mut [T], random: &mut dyn Rng) {
    let mut i = list.len();
    while i > 1 {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
}

/// `Direction.Plane.HORIZONTAL.shuffledCopy(random)` (`Direction`)
/// = `Util.shuffledCopy(faces, random)` (`Util`) over
/// `[NORTH, EAST, SOUTH, WEST]` (`Direction`).
fn shuffle_horizontal(random: &mut dyn Rng) -> Vec<Direction> {
    let mut list = Direction::PLANE_HORIZONTAL.to_vec();
    shuffle(&mut list, random);
    list
}

// ---------------------------------------------------------------------------
// SeagrassFeature
// ---------------------------------------------------------------------------

/// `SeagrassBlock.mayPlaceOn` (`SeagrassBlock`) and
/// `TallSeagrassBlock.mayPlaceOn` (`TallSeagrassBlock`), called
/// through `VegetationBlock.canSurvive` (`VegetationBlock`).
fn may_place_on_seagrass(level: &dyn FeatureLevel, below: BlockPos) -> bool {
    let state = level.get_block_state(below);
    blocks::is_face_sturdy(state, Direction::Up)
        && !blocks::is_in_tag(state, "minecraft:cannot_support_seagrass")
}

/// `state.canSurvive(level, pos)` for the two states `SeagrassFeature` places
/// (`SeagrassBlock` via `VegetationBlock`;
/// `TallSeagrassBlock` — the feature only ever tests the default
/// LOWER state).
fn seagrass_can_survive(state: BlockState, level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    if blocks::is_block(state, "minecraft:tall_seagrass") {
        if state.property("half") == Some("upper") {
            let below = level.get_block_state(pos.below(1));
            return blocks::is_block(below, "minecraft:tall_seagrass")
                && below.property("half") == Some("lower");
        }
        return may_place_on_seagrass(level, pos.below(1))
            && level.get_fluid_state(pos).is_water()
            && fluid_is_full(level.get_block_state(pos));
    }
    may_place_on_seagrass(level, pos.below(1))
}

/// `SeagrassFeature.place` (`SeagrassFeature`).
pub fn place_seagrass(ctx: &mut FeaturePlaceContext, config: &ProbabilityFeatureConfiguration) -> bool {
    let origin = ctx.origin;
    let x = rand_offset_8(ctx.random);
    let z = rand_offset_8(ctx.random);
    let y = ctx
        .level
        .get_height(HeightmapType::OceanFloor, origin.x + x, origin.z + z);
    let grass_pos = BlockPos::new(origin.x + x, y, origin.z + z);
    let mut placed_any = false;
    if is_water(ctx.get_block_state(grass_pos)) {
        // `double < float` promotes the probability to double
        // (`SeagrassFeature`).
        let is_tall = ctx.random.next_double() < config.probability as f64;
        let state = if is_tall {
            blocks::block("minecraft:tall_seagrass")
        } else {
            blocks::block("minecraft:seagrass")
        };
        if seagrass_can_survive(state, ctx.level, grass_pos) {
            if is_tall {
                let upper_state = blocks::set_prop(state, "half", "upper");
                let above = grass_pos.above(1);
                if is_water(ctx.get_block_state(above)) {
                    ctx.level.set_block(grass_pos, state, 2);
                    ctx.level.set_block(above, upper_state, 2);
                }
            } else {
                ctx.level.set_block(grass_pos, state, 2);
            }
            placed_any = true;
        }
    }
    placed_any
}

// ---------------------------------------------------------------------------
// KelpFeature
// ---------------------------------------------------------------------------

/// `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) for
/// `kelp`/`kelp_plant` with `growthDirection = UP`; `canAttachTo` is
/// `!state.is(BlockTags.CANNOT_SUPPORT_KELP)` for both blocks
/// (`KelpBlock`, `KelpPlantBlock`), and the head/body
/// pair is KELP/KELP_PLANT (`KelpBlock`).
fn kelp_can_survive(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let attached_to = level.get_block_state(pos.below(1));
    if blocks::is_in_tag(attached_to, "minecraft:cannot_support_kelp") {
        return false;
    }
    blocks::is_block(attached_to, "minecraft:kelp")
        || blocks::is_block(attached_to, "minecraft:kelp_plant")
        || blocks::is_face_sturdy(attached_to, Direction::Up)
}

/// `KelpFeature.place` (`KelpFeature`).
pub fn place_kelp(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    let mut placed = 0;
    let y = ctx
        .level
        .get_height(HeightmapType::OceanFloor, origin.x, origin.z);
    let mut kelp_pos = BlockPos::new(origin.x, y, origin.z);
    if is_water(ctx.get_block_state(kelp_pos)) {
        let state_top = blocks::block("minecraft:kelp");
        let state = blocks::block("minecraft:kelp_plant");
        let height = 1 + ctx.random.next_int_bound(10);
        let mut h = 0;
        while h <= height {
            if is_water(ctx.get_block_state(kelp_pos))
                && is_water(ctx.get_block_state(kelp_pos.above(1)))
                && kelp_can_survive(ctx.level, kelp_pos)
            {
                if h == height {
                    // `KelpBlock.AGE` = `GrowingPlantHeadBlock.AGE`
                    // (`GrowingPlantHeadBlock`, `AGE_25`),
                    // `nextInt(4) + 20` (`KelpFeature`).
                    let age = ctx.random.next_int_bound(4) + 20;
                    let top = blocks::set_prop(state_top, "age", &age.to_string());
                    ctx.level.set_block(kelp_pos, top, 2);
                    placed += 1;
                } else {
                    ctx.level.set_block(kelp_pos, state, 2);
                }
            } else if h > 0 {
                let below = kelp_pos.below(1);
                if kelp_can_survive(ctx.level, below)
                    && !blocks::is_block(ctx.get_block_state(below.below(1)), "minecraft:kelp")
                {
                    let age = ctx.random.next_int_bound(4) + 20;
                    let top = blocks::set_prop(state_top, "age", &age.to_string());
                    ctx.level.set_block(below, top, 2);
                    placed += 1;
                }
                break;
            }
            kelp_pos = kelp_pos.above(1);
            h += 1;
        }
    }
    placed > 0
}

// ---------------------------------------------------------------------------
// CoralFeature + its three subclasses
// ---------------------------------------------------------------------------

/// `BuiltInRegistries.BLOCK.getRandomElementOf(tag, random)`
/// (`Registry.getRandomElementOf` -> `HolderSet.Named.getRandomElement`,
/// `HolderSet` -> `Util.getRandomSafe`, `Util`):
/// `contents.get(random.nextInt(contents.size()))`, with *no* draw when the
/// tag is absent or empty. `mc_data::tags::get` yields the bound
/// (`HolderSet.Named.contents`) order (`TagLoader.tryBuildTag`'s
/// `LinkedHashSet`, `TagLoader`).
fn random_tag_block(random: &mut dyn Rng, tag: &str) -> Option<BlockState> {
    let ids = mc_data::tags::get("minecraft:block", tag)?;
    if ids.is_empty() {
        return None;
    }
    let index = random.next_int_bound(ids.len() as i32) as usize;
    Some(Block(ids[index] as u16).default_state())
}

/// `CoralFeature.place`'s coral pick (`CoralFeature`):
/// `getRandomElementOf(BlockTags.CORAL_BLOCKS, random)`
/// (`BlockTags`).
fn random_coral_block(random: &mut dyn Rng) -> Option<BlockState> {
    random_tag_block(random, "minecraft:coral_blocks")
}

/// `CoralFeature.placeCoralBlock` (`CoralFeature`).
fn place_coral_block(ctx: &mut FeaturePlaceContext, pos: BlockPos, state: BlockState) -> bool {
    let above = pos.above(1);
    let target = ctx.get_block_state(pos);
    if !(is_water(target) || blocks::is_in_tag(target, "minecraft:corals"))
        || !is_water(ctx.get_block_state(above))
    {
        return false;
    }
    ctx.level.set_block(pos, state, 3);
    if ctx.random.next_float() < 0.25 {
        // `BlockTags.CORALS` (`BlockTags`) — 5 coral plants + 5 fans.
        if let Some(coral) = random_tag_block(ctx.random, "minecraft:corals") {
            ctx.level.set_block(above, coral, 2);
        }
    } else if ctx.random.next_float() < 0.05 {
        let pickles = ctx.random.next_int_bound(4) + 1;
        let pickle = blocks::set_prop(
            blocks::block("minecraft:sea_pickle"),
            "pickles",
            &pickles.to_string(),
        );
        ctx.level.set_block(above, pickle, 2);
    }
    // `Direction.Plane.HORIZONTAL` order is `[NORTH, EAST, SOUTH, WEST]`
    // (`Direction`); every direction draws a float.
    for direction in Direction::PLANE_HORIZONTAL {
        if ctx.random.next_float() < 0.2 {
            let relative_pos = pos.relative(direction);
            if is_water(ctx.get_block_state(relative_pos)) {
                // `BlockTags.WALL_CORALS` (`BlockTags`).
                if let Some(coral) = random_tag_block(ctx.random, "minecraft:wall_corals") {
                    let mut fan_state = coral;
                    // `BaseCoralWallFanBlock.FACING` (`BaseCoralWallFanBlock`);
                    // the default state is `FACING = NORTH, WATERLOGGED = true`
                    // (`BaseCoralWallFanBlock`), so only the facing is
                    // overwritten and WATERLOGGED stays true.
                    if fan_state.property("facing").is_some() {
                        fan_state = blocks::set_prop(fan_state, "facing", direction.name());
                    }
                    ctx.level.set_block(relative_pos, fan_state, 2);
                }
            }
        }
    }
    true
}

/// `CoralTreeFeature.placeFeature` (`CoralTreeFeature`).
fn place_tree_feature(ctx: &mut FeaturePlaceContext, feature: &PlacedRef) -> bool {
    let mut pos = ctx.origin;
    let trunck_height = ctx.random.next_int_bound(3) + 1;
    for _ in 0..trunck_height {
        if !place_configured_coral(ctx, feature, pos) {
            return true;
        }
        pos = pos.above(1);
    }
    let trunk_top_pos = pos;
    let n_branches = ctx.random.next_int_bound(3) + 2;
    let directions = shuffle_horizontal(ctx.random);
    for branch_direction in directions.iter().take(n_branches as usize) {
        let branch_direction = *branch_direction;
        pos = trunk_top_pos.relative(branch_direction);
        let branch_height = ctx.random.next_int_bound(5) + 2;
        let mut segment_length = 0;
        let mut j = 0;
        while j < branch_height && place_configured_coral(ctx, feature, pos) {
            segment_length += 1;
            pos = pos.above(1);
            if j == 0 || (segment_length >= 2 && ctx.random.next_float() < 0.25) {
                pos = pos.relative(branch_direction);
                segment_length = 0;
            }
            j += 1;
        }
    }
    true
}

/// `CoralMushroomFeature.placeFeature` (`CoralMushroomFeature`).
fn place_mushroom_feature(ctx: &mut FeaturePlaceContext, state: BlockState) -> bool {
    let origin = ctx.origin;
    let height = ctx.random.next_int_bound(3) + 3;
    let width = ctx.random.next_int_bound(3) + 3;
    let length = ctx.random.next_int_bound(3) + 3;
    let sink_value = ctx.random.next_int_bound(3) + 1;
    for x in 0..=width {
        for y in 0..=height {
            for z in 0..=length {
                let pos = BlockPos::new(origin.x + x, origin.y + y, origin.z + z)
                    .offset(0, -sink_value, 0);
                if (x != 0 && x != width || y != 0 && y != height)
                    && (z != 0 && z != length || y != 0 && y != height)
                    && (x != 0 && x != width || z != 0 && z != length)
                    && (x == 0 || x == width || y == 0 || y == height || z == 0 || z == length)
                    && !(ctx.random.next_float() < 0.1)
                    && !place_coral_block(ctx, pos, state)
                {
                    // Empty body in vanilla (`CoralMushroomFeature`):
                    // `placeCoralBlock` is called for its side effects only.
                }
            }
        }
    }
    true
}

/// `CoralClawFeature.placeFeature` (`CoralClawFeature`).
fn place_claw_feature(ctx: &mut FeaturePlaceContext, feature: &PlacedRef) -> bool {
    let origin = ctx.origin;
    if !place_configured_coral(ctx, feature, origin) {
        return false;
    }
    let claw_direction = Direction::get_random_horizontal(ctx.random);
    let n_branches = ctx.random.next_int_bound(2) + 2;
    // `Util.toShuffledList(Stream.of(claw, cw, ccw), random)`
    // (`CoralClawFeature`, `Util`).
    let mut possible_directions = vec![
        claw_direction,
        clock_wise(claw_direction),
        counter_clock_wise(claw_direction),
    ];
    shuffle(&mut possible_directions, ctx.random);
    for branch_direction in possible_directions.iter().take(n_branches as usize) {
        let branch_direction = *branch_direction;
        let mut pos = origin.relative(branch_direction);
        let sideway_length = ctx.random.next_int_bound(2) + 1;
        let inway_length;
        let segment_direction;
        if branch_direction == claw_direction {
            segment_direction = claw_direction;
            inway_length = ctx.random.next_int_bound(3) + 2;
        } else {
            pos = pos.above(1);
            // `Util.getRandom([branchDirection, UP], random)`
            // (`CoralClawFeature`, `Util`).
            segment_direction = if ctx.random.next_int_bound(2) == 0 {
                branch_direction
            } else {
                Direction::Up
            };
            inway_length = ctx.random.next_int_bound(3) + 3;
        }
        let mut i = 0;
        while i < sideway_length && place_configured_coral(ctx, feature, pos) {
            pos = pos.relative(segment_direction);
            i += 1;
        }
        pos = pos.relative(segment_direction.opposite());
        pos = pos.above(1);
        for _ in 0..inway_length {
            pos = pos.relative(claw_direction);
            if !place_configured_coral(ctx, feature, pos) {
                break;
            }
            if ctx.random.next_float() < 0.25 {
                pos = pos.above(1);
            }
        }
    }
    true
}

/// `CoralTreeFeature.place` (`CoralTreeFeature`): the configured placed feature places every trunk and
/// branch position. 26.3 has no random coral block here; the feature itself is `coral/*_block`.
pub fn place_coral_tree(ctx: &mut FeaturePlaceContext, feature: &PlacedRef) -> bool {
    place_tree_feature(ctx, feature)
}

/// `place_configured_coral` = `this.feature.value().place(level, chunkGenerator, random, pos)`
/// (`CoralTreeFeature`, `CoralClawFeature`).
fn place_configured_coral(ctx: &mut FeaturePlaceContext, feature: &PlacedRef, pos: BlockPos) -> bool {
    feature
        .get(ctx.registry)
        .place(ctx.level, ctx.worldgen, ctx.registry, ctx.random, pos)
}

/// `CoralMushroomFeature` entry (`CoralFeature` +
/// `CoralMushroomFeature`).
pub fn place_coral_mushroom(ctx: &mut FeaturePlaceContext) -> bool {
    let Some(state) = random_coral_block(ctx.random) else {
        return false;
    };
    place_mushroom_feature(ctx, state)
}

/// `CoralClawFeature.place` (`CoralClawFeature`), configured-feature placement as for `place_coral_tree`.
pub fn place_coral_claw(ctx: &mut FeaturePlaceContext, feature: &PlacedRef) -> bool {
    place_claw_feature(ctx, feature)
}

// ---------------------------------------------------------------------------
// SeaPickleFeature
// ---------------------------------------------------------------------------

/// `SeaPickleBlock.canSurvive` (`SeaPickleBlock`) ->
/// `SeaPickleBlock.mayPlaceOn` (`SeaPickleBlock`).
fn sea_pickle_can_survive(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let below = level.get_block_state(pos.below(1));
    up_face_nonempty(below) || blocks::is_face_sturdy(below, Direction::Up)
}

/// `SeaPickleFeature.place` (`SeaPickleFeature`).
pub fn place_sea_pickle(ctx: &mut FeaturePlaceContext, config: &CountConfiguration) -> bool {
    let origin = ctx.origin;
    let mut placed = 0;
    let count = config.count.sample(ctx.random);
    for _ in 0..count {
        let x = rand_offset_8(ctx.random);
        let z = rand_offset_8(ctx.random);
        let y = ctx
            .level
            .get_height(HeightmapType::OceanFloor, origin.x + x, origin.z + z);
        let pickle_pos = BlockPos::new(origin.x + x, y, origin.z + z);
        // `Blocks.SEA_PICKLE.defaultBlockState().setValue(PICKLES, nextInt(4) + 1)`
        // (`SeaPickleFeature`); PICKLES = 1..=4
        // (`SeaPickleBlock`, default `PICKLES = 1, WATERLOGGED = true`
        // at `SeaPickleBlock`), so only `pickles` is overwritten.
        let pickles = ctx.random.next_int_bound(4) + 1;
        let pickle_state = blocks::set_prop(
            blocks::block("minecraft:sea_pickle"),
            "pickles",
            &pickles.to_string(),
        );
        if is_water(ctx.get_block_state(pickle_pos)) && sea_pickle_can_survive(ctx.level, pickle_pos) {
            ctx.level.set_block(pickle_pos, pickle_state, 2);
            placed += 1;
        }
    }
    placed > 0
}
