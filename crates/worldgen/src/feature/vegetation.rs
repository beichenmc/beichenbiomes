//! `feature/{SimpleBlockFeature,BlockColumnFeature,BlockPileFeature,BambooFeature,VinesFeature,
//! NetherForestVegetationFeature,TwistingVinesFeature,WeepingVinesFeature} Java` +
//! `configurations/{SimpleBlockConfiguration,BlockColumnConfiguration,BlockPileConfiguration,
//! ProbabilityFeatureConfiguration,NetherForestVegetationConfig,TwistingVinesConfig} Java`
//! + the block helpers those features call (`MossyCarpetBlock.placeAt`,
//! `DoublePlantBlock.placeAt`, `BambooStalkBlock.canSurvive`, `VineBlock`,
//! `MultifaceBlock.canAttachTo`, `FireBlock`/`SoulFireBlock` survival,
//! `GrowingPlantHeadBlock.AGE`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{self, HeightmapType};
use crate::feature::predicates::BlockPredicate;
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::{
    next_int_between, Axis, Direction, FeatureLevel, FeaturePlaceContext, PosExt,
};

// ---------------------------------------------------------------------------
// Configurations
// ---------------------------------------------------------------------------

/// `SimpleBlockConfiguration` (`SimpleBlockConfiguration`).
#[derive(Clone, Debug)]
pub struct SimpleBlockConfiguration {
    /// `toPlace` (`SimpleBlockConfiguration`).
    pub to_place: BlockStateProvider,
    /// `scheduleTick` — `Codec.BOOL.optionalFieldOf("schedule_tick", false)`
    /// (`SimpleBlockConfiguration`).
    pub schedule_tick: bool,
}

impl SimpleBlockConfiguration {
    /// `SimpleBlockConfiguration.CODEC` (`SimpleBlockConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            to_place: BlockStateProvider::parse(&v["to_place"]),
            schedule_tick: v["schedule_tick"].as_bool().unwrap_or(false),
        }
    }
}

/// `BlockColumnConfiguration.Layer` (`BlockColumnConfiguration`).
#[derive(Clone, Debug)]
pub struct BlockColumnLayer {
    /// `IntProviders.NON_NEGATIVE_CODEC.fieldOf("height")` (`BlockColumnConfiguration`).
    pub height: IntProvider,
    /// `BlockStateProvider.CODEC.fieldOf("provider")` (`BlockColumnConfiguration`).
    pub state: BlockStateProvider,
}

/// `BlockColumnConfiguration` (`BlockColumnConfiguration`).
#[derive(Clone, Debug)]
pub struct BlockColumnConfiguration {
    /// `layers` (`BlockColumnConfiguration`).
    pub layers: Vec<BlockColumnLayer>,
    /// `direction` (`BlockColumnConfiguration`).
    pub direction: Direction,
    /// `allowed_placement` (`BlockColumnConfiguration`).
    pub allowed_placement: BlockPredicate,
    /// `prioritize_tip` (`BlockColumnConfiguration`).
    pub prioritize_tip: bool,
}

impl BlockColumnConfiguration {
    /// `BlockColumnConfiguration.CODEC` (`BlockColumnConfiguration`).
    pub fn parse(v: &Value) -> Self {
        let layers = v["layers"]
            .as_array()
            .unwrap_or_else(|| panic!("block_column needs layers: {v}"))
            .iter()
            .map(|layer| BlockColumnLayer {
                height: IntProvider::parse(&layer["height"]),
                state: BlockStateProvider::parse(&layer["provider"]),
            })
            .collect();
        Self {
            layers,
            direction: Direction::parse(v["direction"].as_str().unwrap()),
            allowed_placement: BlockPredicate::parse(&v["allowed_placement"]),
            prioritize_tip: v["prioritize_tip"].as_bool().unwrap(),
        }
    }
}

/// `BlockPileConfiguration` (`BlockPileConfiguration`).
#[derive(Clone, Debug)]
pub struct BlockPileConfiguration {
    /// `stateProvider` (`BlockPileConfiguration`).
    pub state_provider: BlockStateProvider,
}

impl BlockPileConfiguration {
    /// `BlockPileConfiguration.CODEC` (`BlockPileConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            state_provider: BlockStateProvider::parse(&v["state_provider"]),
        }
    }
}

/// `ProbabilityFeatureConfiguration` (`ProbabilityFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct ProbabilityFeatureConfiguration {
    /// `probability` (`ProbabilityFeatureConfiguration`).
    pub probability: f32,
}

impl ProbabilityFeatureConfiguration {
    /// `ProbabilityFeatureConfiguration.CODEC` (`ProbabilityFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            probability: v["probability"].as_f64().unwrap() as f32,
        }
    }
}

/// `NetherForestVegetationConfig` (`NetherForestVegetationConfig`).
#[derive(Clone, Debug)]
pub struct NetherForestVegetationConfig {
    /// `stateProvider` (inherited from `BlockPileConfiguration`).
    pub state_provider: BlockStateProvider,
    /// `spreadWidth` (`NetherForestVegetationConfig`).
    pub spread_width: i32,
    /// `spreadHeight` (`NetherForestVegetationConfig`).
    pub spread_height: i32,
}

impl NetherForestVegetationConfig {
    /// `NetherForestVegetationConfig.CODEC` (`NetherForestVegetationConfig`).
    pub fn parse(v: &Value) -> Self {
        Self {
            state_provider: BlockStateProvider::parse(&v["state_provider"]),
            spread_width: v["spread_width"].as_i64().unwrap() as i32,
            spread_height: v["spread_height"].as_i64().unwrap() as i32,
        }
    }
}

/// `TwistingVinesConfig` (`TwistingVinesConfig`).
#[derive(Clone, Debug)]
pub struct TwistingVinesConfig {
    /// `spreadWidth` (`TwistingVinesConfig`).
    pub spread_width: i32,
    /// `spreadHeight` (`TwistingVinesConfig`).
    pub spread_height: i32,
    /// `maxHeight` (`TwistingVinesConfig`).
    pub max_height: i32,
}

impl TwistingVinesConfig {
    /// `TwistingVinesConfig.CODEC` (`TwistingVinesConfig`).
    pub fn parse(v: &Value) -> Self {
        Self {
            spread_width: v["spread_width"].as_i64().unwrap() as i32,
            spread_height: v["spread_height"].as_i64().unwrap() as i32,
            max_height: v["max_height"].as_i64().unwrap() as i32,
        }
    }
}

// ---------------------------------------------------------------------------
// `minecraft:simple_block`
// ---------------------------------------------------------------------------

/// `SimpleBlockFeature.place` (`SimpleBlockFeature`).
pub fn place_simple_block(
    ctx: &mut FeaturePlaceContext,
    config: &SimpleBlockConfiguration,
) -> bool {
    let origin = ctx.origin;
    // `config.toPlace().getOptionalState(level, random, origin)`
    // (`SimpleBlockFeature`).
    let Some(state_to_place) = config.to_place.get_optional_state(ctx.level, ctx.random, origin)
    else {
        return false;
    };

    // `stateToPlace.canSurvive(level, origin)` (`SimpleBlockFeature`).
    if !state_can_survive(state_to_place, ctx.level, origin) {
        return false;
    }

    let veg = &*VEG_SURVIVE_TABLE;
    let kind = veg.kinds[state_to_place.0 as usize];
    if veg.double_plant_blocks[state_to_place.block().0 as usize] {
        // `SimpleBlockFeature` (26.3): a non-air cell above is allowed only when it has the same fluid state
        // as the placed block and is replaceable (tall seagrass in water). 26.2 required air (`isEmptyBlock`).
        let above = ctx.level.get_block_state(origin.above(1));
        if !above.is_air()
            && (blocks::fluid_state_of(state_to_place) != blocks::fluid_state_of(above)
                || blocks::FluidState::amount_of(state_to_place) != blocks::FluidState::amount_of(above)
                || !blocks::is_replaceable(above))
        {
            return false;
        }
        double_plant_place_at(ctx, state_to_place, origin);
    } else if matches!(kind, VegSurviveKind::PaleMossBottom | VegSurviveKind::PaleMossTop) {
        // `SimpleBlockFeature`:
        // `MossyCarpetBlock.placeAt(level, origin, level.getRandom(), 2)`.
        mossy_carpet_place_at(ctx, origin);
    } else {
        // `level.setBlock(origin, stateToPlace, 2)` (`SimpleBlockFeature`).
        ctx.level.set_block(origin, state_to_place, 2);
    }

    // `if (config.scheduleTick()) level.scheduleTick(origin, ...)`
    // (`SimpleBlockFeature`): the tick is not applicable here — the
    // port's `FeatureLevel` has no scheduled-tick queue and a `WorldGenRegion`
    // tick is a gameplay-side effect. The block write above is unaffected.
    let _ = config.schedule_tick;

    // `return true` (`SimpleBlockFeature`).
    true
}

/// `DoublePlantBlock` subclasses (`Blocks`): `DoublePlantBlock` itself
/// (tall_grass, large_fern), `TallFlowerBlock` (sunflower, lilac, rose_bush,
/// peony), `SmallDripleafBlock` (`SmallDripleafBlock`),
/// `PitcherCropBlock` (`PitcherCropBlock`), `TallSeagrassBlock`
/// (`TallSeagrassBlock`).
fn is_double_plant(name: &str) -> bool {
    matches!(
        name,
        "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
            | "minecraft:small_dripleaf"
            | "minecraft:pitcher_plant"
            | "minecraft:pitcher_crop"
            | "minecraft:tall_seagrass"
    )
}

/// `DoublePlantBlock.placeAt` (`DoublePlantBlock`).
fn double_plant_place_at(ctx: &mut FeaturePlaceContext, state: BlockState, lower_pos: BlockPos) {
    let upper_pos = lower_pos.above(1);
    let lower = copy_waterlogged_from(ctx, lower_pos, blocks::set_prop(state, "half", "lower"));
    ctx.level.set_block(lower_pos, lower, 2);
    let upper = copy_waterlogged_from(ctx, upper_pos, blocks::set_prop(state, "half", "upper"));
    ctx.level.set_block(upper_pos, upper, 2);
}

/// `DoublePlantBlock.copyWaterloggedFrom` (`DoublePlantBlock`) with
/// `LevelReader.isWaterAt` (`LevelReader`).
fn copy_waterlogged_from(
    ctx: &FeaturePlaceContext,
    pos: BlockPos,
    state: BlockState,
) -> BlockState {
    if state.property("waterlogged").is_none() {
        return state;
    }
    let water = ctx.level.get_fluid_state(pos).is_water();
    blocks::set_prop(state, "waterlogged", if water { "true" } else { "false" })
}

// ---------------------------------------------------------------------------
// `minecraft:block_column`
// ---------------------------------------------------------------------------

/// `BlockColumnFeature.place` (`BlockColumnFeature`).
pub fn place_block_column(ctx: &mut FeaturePlaceContext, config: &BlockColumnConfiguration) -> bool {
    let layer_count = config.layers.len();
    let mut layer_heights = Vec::with_capacity(layer_count);
    let mut total_height = 0;
    // `layerHeights[i] = config.layers().get(i).height().sample(random)`
    // (`BlockColumnFeature`).
    for layer in &config.layers {
        let height = layer.height.sample(ctx.random);
        layer_heights.push(height);
        total_height += height;
    }
    if total_height == 0 {
        return false;
    }

    // `nextPos = origin.mutable().move(config.direction())`
    // (`BlockColumnFeature`).
    let mut next_pos = ctx.origin.relative(config.direction);
    let mut y = 0;
    while y < total_height {
        // `!config.allowedPlacement().test(level, nextPos)` (`BlockColumnFeature`).
        if !config.allowed_placement.test(ctx.level, next_pos) {
            truncate(&mut layer_heights, total_height, y, config.prioritize_tip);
            break;
        }
        next_pos = next_pos.relative(config.direction);
        y += 1;
    }

    // `BlockColumnFeature`.
    let mut place_pos = ctx.origin;
    for (i, &count) in layer_heights.iter().enumerate() {
        if count != 0 {
            let layer = &config.layers[i];
            for _ in 0..count {
                let state = layer.state.get_state(ctx.level, ctx.random, place_pos);
                ctx.level.set_block(place_pos, state, 2);
                place_pos = place_pos.relative(config.direction);
            }
        }
    }

    true
}

/// `BlockColumnFeature.truncate` (`BlockColumnFeature`).
fn truncate(layer_heights: &mut [i32], total_height: i32, new_height: i32, prioritize_tip: bool) {
    let mut amount_to_remove = total_height - new_height;
    let direction = if prioritize_tip { 1 } else { -1 };
    let mut i = if prioritize_tip {
        0
    } else {
        layer_heights.len() as i32 - 1
    };
    let end = if prioritize_tip {
        layer_heights.len() as i32
    } else {
        -1
    };
    while i != end && amount_to_remove > 0 {
        let this_layer = layer_heights[i as usize];
        let to_remove = this_layer.min(amount_to_remove);
        amount_to_remove -= to_remove;
        layer_heights[i as usize] -= to_remove;
        i += direction;
    }
}

// ---------------------------------------------------------------------------
// `minecraft:block_pile`
// ---------------------------------------------------------------------------

/// `BlockPileFeature.place` (`BlockPileFeature`).
pub fn place_block_pile(ctx: &mut FeaturePlaceContext, config: &BlockPileConfiguration) -> bool {
    let origin = ctx.origin;
    // `if (origin.getY() < level.getMinY() + 5)` (`BlockPileFeature`).
    if origin.y < ctx.level.min_y() + 5 {
        return false;
    }

    let xr = 2 + ctx.random.next_int_bound(2);
    let zr = 2 + ctx.random.next_int_bound(2);

    // `BlockPos.betweenClosed(origin.offset(-xr, 0, -zr), origin.offset(xr, 1, zr))`
    // (`BlockPileFeature`): the cursor advances x fastest, then y, then
    // z (`BlockPos`).
    for z in origin.z - zr..=origin.z + zr {
        for y in origin.y..=origin.y + 1 {
            for x in origin.x - xr..=origin.x + xr {
                let block_pos = BlockPos::new(x, y, z);
                let xd = origin.x - x;
                let zd = origin.z - z;
                // `xd * xd + zd * zd <= random.nextFloat() * 10.0F - random.nextFloat() * 6.0F`
                // (`BlockPileFeature`).
                if (xd * xd + zd * zd) as f32
                    <= ctx.random.next_float() * 10.0 - ctx.random.next_float() * 6.0
                {
                    try_place_pile_block(ctx, config, block_pos);
                } else if ctx.random.next_float() < 0.031 {
                    // `BlockPileFeature`.
                    try_place_pile_block(ctx, config, block_pos);
                }
            }
        }
    }

    true
}

/// `BlockPileFeature.tryPlaceBlock` (`BlockPileFeature`).
fn try_place_pile_block(
    ctx: &mut FeaturePlaceContext,
    config: &BlockPileConfiguration,
    block_pos: BlockPos,
) {
    if !ctx.level.get_block_state(block_pos).is_air() {
        return;
    }
    if !pile_may_place_on(ctx, block_pos) {
        return;
    }
    let state = config
        .state_provider
        .get_state(ctx.level, ctx.random, block_pos);
    // `level.setBlock(blockPos, ..., 260)` (`BlockPileFeature`).
    ctx.level.set_block(block_pos, state, 260);
}

/// `BlockPileFeature.mayPlaceOn` (`BlockPileFeature`).
fn pile_may_place_on(ctx: &mut FeaturePlaceContext, block_pos: BlockPos) -> bool {
    let below = block_pos.below(1);
    let below_state = ctx.level.get_block_state(below);
    if blocks::is_block(below_state, "minecraft:dirt_path") {
        // `random.nextBoolean()` (`BlockPileFeature`).
        ctx.random.next_boolean()
    } else {
        // `belowState.isFaceSturdy(level, below, Direction.UP)`
        // (`BlockPileFeature`).
        blocks::is_face_sturdy(below_state, Direction::Up)
    }
}

// ---------------------------------------------------------------------------
// `minecraft:bamboo`
// ---------------------------------------------------------------------------

/// `BambooFeature.BAMBOO_TRUNK` (`BambooFeature`):
/// `AGE=1, LEAVES=NONE, STAGE=0`.
fn bamboo_trunk() -> BlockState {
    let state = blocks::block("minecraft:bamboo");
    let state = blocks::set_prop(state, "age", "1");
    let state = blocks::set_prop(state, "leaves", "none");
    blocks::set_prop(state, "stage", "0")
}

/// `BambooFeature.BAMBOO_FINAL_LARGE` (`BambooFeature`):
/// `LEAVES=LARGE, STAGE=1`.
fn bamboo_final_large() -> BlockState {
    let state = blocks::set_prop(bamboo_trunk(), "leaves", "large");
    blocks::set_prop(state, "stage", "1")
}

/// `BambooFeature.BAMBOO_TOP_LARGE` (`BambooFeature`): `LEAVES=LARGE`.
fn bamboo_top_large() -> BlockState {
    blocks::set_prop(bamboo_trunk(), "leaves", "large")
}

/// `BambooFeature.BAMBOO_TOP_SMALL` (`BambooFeature`): `LEAVES=SMALL`.
fn bamboo_top_small() -> BlockState {
    blocks::set_prop(bamboo_trunk(), "leaves", "small")
}

/// `BambooFeature.place` (`BambooFeature`).
pub fn place_bamboo(ctx: &mut FeaturePlaceContext, config: &ProbabilityFeatureConfiguration) -> bool {
    let origin = ctx.origin;
    let mut placed = 0;
    // `if (level.isEmptyBlock(bambooPos))` (`BambooFeature`).
    if ctx.level.get_block_state(origin).is_air() {
        // `Blocks.BAMBOO.defaultBlockState().canSurvive(level, bambooPos)`
        // (`BambooFeature`) -> `BambooStalkBlock.canSurvive`
        // (`BambooStalkBlock`).
        if blocks::is_in_tag(
            ctx.level.get_block_state(origin.below(1)),
            "minecraft:supports_bamboo",
        ) {
            // `int height = random.nextInt(12) + 5` (`BambooFeature`).
            let height = ctx.random.next_int_bound(12) + 5;
            // `if (random.nextFloat() < config.probability)` (`BambooFeature`).
            if ctx.random.next_float() < config.probability {
                let r = ctx.random.next_int_bound(4) + 1;
                for xx in origin.x - r..=origin.x + r {
                    for zz in origin.z - r..=origin.z + r {
                        let xd = xx - origin.x;
                        let zd = zz - origin.z;
                        if xd * xd + zd * zd <= r * r {
                            // `podzolPos.set(xx, level.getHeight(WORLD_SURFACE, xx, zz) - 1, zz)`
                            // (`BambooFeature`).
                            let y = ctx
                                .level
                                .get_height(HeightmapType::WorldSurface, xx, zz)
                                - 1;
                            let podzol_pos = BlockPos::new(xx, y, zz);
                            if blocks::is_in_tag(
                                ctx.level.get_block_state(podzol_pos),
                                "minecraft:beneath_bamboo_podzol_replaceable",
                            ) {
                                ctx.level
                                    .set_block(podzol_pos, blocks::block("minecraft:podzol"), 2);
                            }
                        }
                    }
                }
            }

            // `for (int i = 0; i < height && level.isEmptyBlock(bambooPos); i++)`
            // (`BambooFeature`).
            let mut bamboo_pos = origin;
            let mut i = 0;
            while i < height && ctx.level.get_block_state(bamboo_pos).is_air() {
                ctx.level.set_block(bamboo_pos, bamboo_trunk(), 2);
                bamboo_pos = bamboo_pos.above(1);
                i += 1;
            }

            // `if (bambooPos.getY() - origin.getY() >= 3)` (`BambooFeature`).
            if bamboo_pos.y - origin.y >= 3 {
                ctx.level.set_block(bamboo_pos, bamboo_final_large(), 2);
                bamboo_pos = bamboo_pos.below(1);
                ctx.level.set_block(bamboo_pos, bamboo_top_large(), 2);
                bamboo_pos = bamboo_pos.below(1);
                ctx.level.set_block(bamboo_pos, bamboo_top_small(), 2);
            }
        }

        // `placed++` (`BambooFeature`).
        placed += 1;
    }

    // `return placed > 0` (`BambooFeature`).
    placed > 0
}

// ---------------------------------------------------------------------------
// `minecraft:vines`
// ---------------------------------------------------------------------------

/// `VineBlock.getPropertyForFace` (`VineBlock`) over
/// `PipeBlock.PROPERTY_BY_DIRECTION` minus `DOWN` (`VineBlock`).
fn vine_property_for_face(direction: Direction) -> &'static str {
    match direction {
        Direction::Up => "up",
        Direction::North => "north",
        Direction::East => "east",
        Direction::South => "south",
        Direction::West => "west",
        Direction::Down => panic!("vines have no down property"),
    }
}

/// `VinesFeature.place` (`VinesFeature`).
pub fn place_vines(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `if (!level.isEmptyBlock(origin)) return false` (`VinesFeature`).
    if !ctx.level.get_block_state(origin).is_air() {
        return false;
    }

    // `for (Direction direction : Direction.values())` (`VinesFeature`).
    for direction in Direction::VALUES {
        if direction != Direction::Down
            && is_acceptable_neighbour(ctx.level, origin.relative(direction), direction)
        {
            let state = blocks::block("minecraft:vine");
            let state = blocks::set_prop(state, vine_property_for_face(direction), "true");
            ctx.level.set_block(origin, state, 2);
            return true;
        }
    }

    false
}

/// `VineBlock.isAcceptableNeighbour` (`VineBlock`) ->
/// `MultifaceBlock.canAttachTo` (`MultifaceBlock`).
pub(crate) fn is_acceptable_neighbour(
    level: &dyn FeatureLevel,
    neighbour_pos: BlockPos,
    direction_to_neighbour: Direction,
) -> bool {
    can_attach_to(level, direction_to_neighbour, neighbour_pos)
}

/// `MultifaceBlock.canAttachTo(level, directionTowardsNeighbour, neighbourPos, state)`
/// (`MultifaceBlock`): the neighbour's block-support shape or its
/// collision shape must be full towards the attachment face.
fn can_attach_to(
    level: &dyn FeatureLevel,
    direction_towards_neighbour: Direction,
    neighbour_pos: BlockPos,
) -> bool {
    let neighbour_state = level.get_block_state(neighbour_pos);
    let face = direction_towards_neighbour.opposite();
    // `Block.isFaceFull(neighbourState.getBlockSupportShape(...), opposite)`:
    // `mc-data`'s `sturdy_faces` is exactly `isFaceSturdy(.., d, SupportType.FULL)`
    // (`BlockStatePhysics::sturdy_faces`, `SupportType`).
    blocks::is_face_sturdy(neighbour_state, face)
        // `Block.isFaceFull(neighbourState.getCollisionShape(...), opposite)`.
        || collision_face_full(neighbour_state, face)
}

/// `Block.isFaceFull(state.getCollisionShape(level, pos), direction)`
/// (`Block`) — the union of the collision boxes covers the whole
/// 16×16 face (`VoxelShape` rasterises at 1/16 resolution; vanilla shapes are
/// 1/16-aligned).
#[inline(always)]
fn collision_face_full(state: BlockState, face: Direction) -> bool {
    static LUT: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
        let count = BlockState::count();
        let mut table = vec![0u8; count];
        for raw in 0..count {
            let st = BlockState(raw as u16);
            let mut bits = 0u8;
            for (di, &dir) in Direction::VALUES.iter().enumerate() {
                if collision_face_full_slow(st, dir) {
                    bits |= 1u8 << di;
                }
            }
            table[raw] = bits;
        }
        table.into_boxed_slice()
    });
    (LUT[state.0 as usize] & (1u8 << (face as usize))) != 0
}

fn collision_face_full_slow(state: BlockState, face: Direction) -> bool {
    let mut rects: Vec<[f64; 4]> = Vec::new();
    for box3 in state.collision_shape() {
        let (u0, u1, v0, v1) = match face.axis() {
            Axis::Y => (box3.min_x, box3.max_x, box3.min_z, box3.max_z),
            Axis::X => (box3.min_y, box3.max_y, box3.min_z, box3.max_z),
            Axis::Z => (box3.min_x, box3.max_x, box3.min_y, box3.max_y),
        };
        if u1 > u0 && v1 > v0 {
            rects.push([u0 * 16.0, u1 * 16.0, v0 * 16.0, v1 * 16.0]);
        }
    }
    if rects.is_empty() {
        return false;
    }
    let mut cuts: Vec<f64> = vec![0.0, 16.0];
    for r in &rects {
        cuts.push(r[0]);
        cuts.push(r[1]);
    }
    cuts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    cuts.dedup();
    for pair in cuts.windows(2) {
        let (u0, u1) = (pair[0], pair[1]);
        if u1 <= u0 {
            continue;
        }
        let mid = (u0 + u1) / 2.0;
        let mut spans: Vec<(f64, f64)> = rects
            .iter()
            .filter(|r| r[0] <= mid && mid <= r[1])
            .map(|r| (r[2], r[3]))
            .collect();
        spans.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let mut covered = 0.0_f64;
        for (v0, v1) in spans {
            if v0 > covered {
                return false;
            }
            if v1 > covered {
                covered = v1;
            }
            if covered >= 16.0 {
                break;
            }
        }
        if covered < 16.0 {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:nether_forest_vegetation`
// ---------------------------------------------------------------------------

/// `NetherForestVegetationFeature.place` (`NetherForestVegetationFeature`).
pub fn place_nether_forest_vegetation(
    ctx: &mut FeaturePlaceContext,
    config: &NetherForestVegetationConfig,
) -> bool {
    let origin = ctx.origin;
    let below_state = ctx.level.get_block_state(origin.below(1));
    // `if (!belowState.is(BlockTags.NYLIUM)) return false`
    // (`NetherForestVegetationFeature`).
    if !blocks::is_in_tag(below_state, "minecraft:nylium") {
        return false;
    }

    let y = origin.y;
    let min_y = ctx.level.min_y();
    let max_y = min_y + ctx.level.height() - 1;
    // `if (y >= level.getMinY() + 1 && y + 1 <= level.getMaxY())`
    // (`NetherForestVegetationFeature`).
    if y < min_y + 1 || y + 1 > max_y {
        return false;
    }

    let mut placed = 0;
    // `for (int i = 0; i < config.spreadWidth * config.spreadWidth; i++)`
    // (`NetherForestVegetationFeature`).
    for _ in 0..(config.spread_width * config.spread_width) {
        let final_pos = origin.offset(
            ctx.random.next_int_bound(config.spread_width)
                - ctx.random.next_int_bound(config.spread_width),
            ctx.random.next_int_bound(config.spread_height)
                - ctx.random.next_int_bound(config.spread_height),
            ctx.random.next_int_bound(config.spread_width)
                - ctx.random.next_int_bound(config.spread_width),
        );
        let state = config.state_provider.get_state(ctx.level, ctx.random, final_pos);
        if ctx.level.get_block_state(final_pos).is_air()
            && final_pos.y > min_y
            && state_can_survive(state, ctx.level, final_pos)
        {
            ctx.level.set_block(final_pos, state, 2);
            placed += 1;
        }
    }

    placed > 0
}

// ---------------------------------------------------------------------------
// `minecraft:twisting_vines`
// ---------------------------------------------------------------------------

/// `TwistingVinesFeature.place` (`TwistingVinesFeature`).
pub fn place_twisting_vines(ctx: &mut FeaturePlaceContext, config: &TwistingVinesConfig) -> bool {
    let origin = ctx.origin;
    // `if (isInvalidPlacementLocation(level, origin)) return false`
    // (`TwistingVinesFeature`).
    if twisting_is_invalid_placement_location(ctx.level, origin) {
        return false;
    }

    let spread_width = config.spread_width;
    let spread_height = config.spread_height;
    let max_height = config.max_height;

    // `for (int i = 0; i < spreadWidth * spreadWidth; i++)`
    // (`TwistingVinesFeature`).
    for _ in 0..(spread_width * spread_width) {
        let mut place_pos = origin.offset(
            next_int_between(ctx.random, -spread_width, spread_width),
            next_int_between(ctx.random, -spread_height, spread_height),
            next_int_between(ctx.random, -spread_width, spread_width),
        );
        if find_first_air_block_above_ground(ctx, &mut place_pos)
            && !twisting_is_invalid_placement_location(ctx.level, place_pos)
        {
            // `int vineHeight = Mth.nextInt(random, 1, maxHeight)`
            // (`TwistingVinesFeature`).
            let mut vine_height = next_int_between(ctx.random, 1, max_height);
            if ctx.random.next_int_bound(6) == 0 {
                vine_height *= 2;
            }
            if ctx.random.next_int_bound(5) == 0 {
                vine_height = 1;
            }
            twisting_place_vines_column(ctx, place_pos, vine_height, 17, 25);
        }
    }

    true
}

/// `TwistingVinesFeature.findFirstAirBlockAboveGround`
/// (`TwistingVinesFeature`).
fn find_first_air_block_above_ground(
    ctx: &FeaturePlaceContext,
    place_pos: &mut BlockPos,
) -> bool {
    loop {
        *place_pos = place_pos.below(1);
        // `if (level.isOutsideBuildHeight(placePos)) return false`
        // (`TwistingVinesFeature`).
        if ctx.level.is_outside_build_height(place_pos.y) {
            return false;
        }
        if !ctx.level.get_block_state(*place_pos).is_air() {
            break;
        }
    }
    *place_pos = place_pos.above(1);
    true
}

/// `TwistingVinesFeature.placeWeepingVinesColumn` (`TwistingVinesFeature`).
fn twisting_place_vines_column(
    ctx: &mut FeaturePlaceContext,
    mut place_pos: BlockPos,
    total_height: i32,
    min_age: i32,
    max_age: i32,
) {
    for height in 1..=total_height {
        if ctx.level.get_block_state(place_pos).is_air() {
            if height == total_height
                || !ctx.level.get_block_state(place_pos.above(1)).is_air()
            {
                // `Blocks.TWISTING_VINES.defaultBlockState()
                // .setValue(GrowingPlantHeadBlock.AGE, Mth.nextInt(random, minAge, maxAge))`
                // (`TwistingVinesFeature`).
                let age = next_int_between(ctx.random, min_age, max_age);
                let state = blocks::set_prop(
                    blocks::block("minecraft:twisting_vines"),
                    "age",
                    &age.to_string(),
                );
                ctx.level.set_block(place_pos, state, 2);
                break;
            }
            ctx.level
                .set_block(place_pos, blocks::block("minecraft:twisting_vines_plant"), 2);
        }
        place_pos = place_pos.above(1);
    }
}

/// `TwistingVinesFeature.isInvalidPlacementLocation`
/// (`TwistingVinesFeature`).
fn twisting_is_invalid_placement_location(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    if !level.get_block_state(pos).is_air() {
        return true;
    }
    let below = level.get_block_state(pos.below(1));
    !(blocks::is_block(below, "minecraft:netherrack")
        || blocks::is_block(below, "minecraft:warped_nylium")
        || blocks::is_block(below, "minecraft:warped_wart_block"))
}

// ---------------------------------------------------------------------------
// `minecraft:weeping_vines`
// ---------------------------------------------------------------------------

/// `WeepingVinesFeature.place` (`WeepingVinesFeature`).
pub fn place_weeping_vines(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `if (!level.isEmptyBlock(origin)) return false` (`WeepingVinesFeature`).
    if !ctx.level.get_block_state(origin).is_air() {
        return false;
    }
    let state_above = ctx.level.get_block_state(origin.above(1));
    // `if (!stateAbove.is(NETHERRACK) && !stateAbove.is(NETHER_WART_BLOCK)) return false`
    // (`WeepingVinesFeature`).
    if !(blocks::is_block(state_above, "minecraft:netherrack")
        || blocks::is_block(state_above, "minecraft:nether_wart_block"))
    {
        return false;
    }

    place_roof_nether_wart(ctx, origin);
    place_roof_weeping_vines(ctx, origin);
    true
}

/// `WeepingVinesFeature.placeRoofNetherWart` (`WeepingVinesFeature`).
fn place_roof_nether_wart(ctx: &mut FeaturePlaceContext, origin: BlockPos) {
    ctx.level
        .set_block(origin, blocks::block("minecraft:nether_wart_block"), 2);

    for _ in 0..200 {
        let place_pos = origin.offset(
            ctx.random.next_int_bound(6) - ctx.random.next_int_bound(6),
            ctx.random.next_int_bound(2) - ctx.random.next_int_bound(5),
            ctx.random.next_int_bound(6) - ctx.random.next_int_bound(6),
        );
        if !ctx.level.get_block_state(place_pos).is_air() {
            continue;
        }
        let mut neighbours = 0;
        // `for (Direction direction : DIRECTIONS)` (`WeepingVinesFeature`).
        for direction in Direction::VALUES {
            let neighbour = ctx.level.get_block_state(place_pos.relative(direction));
            if blocks::is_block(neighbour, "minecraft:netherrack")
                || blocks::is_block(neighbour, "minecraft:nether_wart_block")
            {
                neighbours += 1;
            }
            if neighbours > 1 {
                break;
            }
        }
        if neighbours == 1 {
            ctx.level
                .set_block(place_pos, blocks::block("minecraft:nether_wart_block"), 2);
        }
    }
}

/// `WeepingVinesFeature.placeRoofWeepingVines` (`WeepingVinesFeature`).
fn place_roof_weeping_vines(ctx: &mut FeaturePlaceContext, origin: BlockPos) {
    for _ in 0..100 {
        let place_pos = origin.offset(
            ctx.random.next_int_bound(8) - ctx.random.next_int_bound(8),
            ctx.random.next_int_bound(2) - ctx.random.next_int_bound(7),
            ctx.random.next_int_bound(8) - ctx.random.next_int_bound(8),
        );
        if !ctx.level.get_block_state(place_pos).is_air() {
            continue;
        }
        let state_above = ctx.level.get_block_state(place_pos.above(1));
        if !(blocks::is_block(state_above, "minecraft:netherrack")
            || blocks::is_block(state_above, "minecraft:nether_wart_block"))
        {
            continue;
        }
        // `int vineHeight = Mth.nextInt(random, 1, 8)` (`WeepingVinesFeature`).
        let mut vine_height = next_int_between(ctx.random, 1, 8);
        if ctx.random.next_int_bound(6) == 0 {
            vine_height *= 2;
        }
        if ctx.random.next_int_bound(5) == 0 {
            vine_height = 1;
        }
        weeping_place_vines_column(ctx, place_pos, vine_height, 17, 25);
    }
}

/// `WeepingVinesFeature.placeWeepingVinesColumn` (`WeepingVinesFeature`).
fn weeping_place_vines_column(
    ctx: &mut FeaturePlaceContext,
    mut place_pos: BlockPos,
    total_height: i32,
    min_age: i32,
    max_age: i32,
) {
    for height in 0..=total_height {
        if ctx.level.get_block_state(place_pos).is_air() {
            if height == total_height
                || !ctx.level.get_block_state(place_pos.below(1)).is_air()
            {
                // `Blocks.WEEPING_VINES.defaultBlockState()
                // .setValue(GrowingPlantHeadBlock.AGE, Mth.nextInt(random, minAge, maxAge))`
                // (`WeepingVinesFeature`).
                let age = next_int_between(ctx.random, min_age, max_age);
                let state = blocks::set_prop(
                    blocks::block("minecraft:weeping_vines"),
                    "age",
                    &age.to_string(),
                );
                ctx.level.set_block(place_pos, state, 2);
                break;
            }
            ctx.level
                .set_block(place_pos, blocks::block("minecraft:weeping_vines_plant"), 2);
        }
        place_pos = place_pos.below(1);
    }
}

// ---------------------------------------------------------------------------
// `BlockState.canSurvive` dispatch for the states worldgen places
// ---------------------------------------------------------------------------

/// `Direction.Plane.HORIZONTAL` iteration order (`Direction`):
/// `NORTH, EAST, SOUTH, WEST`. (`crate::feature::Direction::HORIZONTAL` is
/// `[N, S, W, E]`, which would change the `nextBoolean` order in
/// `MossyCarpetBlock.createTopperWithSideChance`.)
const HORIZONTAL_ORDER: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

/// `BlockBehaviour.BlockStateBase.canSurvive(LevelReader, BlockPos)` for every
/// block the shipped `simple_block` / `nether_forest_vegetation` configs can
/// place (`.vanilla/generated/data/minecraft/worldgen/feature`).
///
/// The mushroom light term reads [`FeatureLevel::light_initialised_at`]: the decorated-before model of the
/// port's light state (see the README, "Mushroom light term"). Vanilla's answer depends on whether the neighbour
/// chunk's `initialize_light` ran first, so this is an approximation with a residual (~1.1% of the measured
/// decisions, the scheduling race).
#[derive(Clone, Copy)]
enum VegSurviveKind {
    AlwaysTrue,
    SupportsVegetation,
    SupportsDryVegetation,
    SupportsAzalea,
    SupportsCrimsonRoots,
    SupportsWarpedRoots,
    SupportsNetherSprouts,
    SupportsCrimsonFungus,
    SupportsWarpedFungus,
    Mushroom,
    MossCarpet,
    PaleMossBottom,
    PaleMossTop,
    LilyPad,
    LeafLitter,
    SporeBlossom,
    Fire,
    SoulFire,
    SupportsCrops,
    TallSeagrassUpper,
    TallSeagrassLower,
    Seagrass,
    SmallDripleafUpper,
    SmallDripleafLower,
}

struct VegSurviveTable {
    kinds: Box<[VegSurviveKind]>,
    double_plant_blocks: Box<[bool]>,
    supports_vegetation: &'static [u64],
    supports_dry_vegetation: &'static [u64],
    supports_azalea: &'static [u64],
    supports_crimson_roots: &'static [u64],
    supports_warped_roots: &'static [u64],
    supports_nether_sprouts: &'static [u64],
    supports_crimson_fungus: &'static [u64],
    supports_warped_fungus: &'static [u64],
    overrides_mushroom_light: &'static [u64],
    supports_lily_pad: &'static [u64],
    unstable_bottom_center: &'static [u64],
    soul_fire_base: &'static [u64],
    supports_crops: &'static [u64],
    cannot_support_seagrass: &'static [u64],
    supports_small_dripleaf: &'static [u64],
}

static VEG_SURVIVE_TABLE: std::sync::LazyLock<VegSurviveTable> = std::sync::LazyLock::new(|| {
    let n_blocks = mc_data::block::block_count();
    let mut double_plant_blocks = vec![false; n_blocks];
    for id in 0..n_blocks {
        let b = mc_data::block::Block(id as u16);
        double_plant_blocks[id] = is_double_plant(b.name());
    }
    let count = BlockState::count();
    let mut kinds = vec![VegSurviveKind::AlwaysTrue; count];
    for id in 0..count {
        let s = BlockState(id as u16);
        kinds[id] = match s.block().name() {
            "minecraft:short_grass"
            | "minecraft:fern"
            | "minecraft:bush"
            | "minecraft:red_shrub"
            | "minecraft:allium"
            | "minecraft:azure_bluet"
            | "minecraft:blue_orchid"
            | "minecraft:closed_eyeblossom"
            | "minecraft:open_eyeblossom"
            | "minecraft:cornflower"
            | "minecraft:dandelion"
            | "minecraft:golden_dandelion"
            | "minecraft:lily_of_the_valley"
            | "minecraft:orange_tulip"
            | "minecraft:oxeye_daisy"
            | "minecraft:pink_tulip"
            | "minecraft:poppy"
            | "minecraft:red_tulip"
            | "minecraft:white_tulip"
            | "minecraft:torchflower"
            | "minecraft:wither_rose"
            | "minecraft:firefly_bush"
            | "minecraft:sweet_berry_bush"
            | "minecraft:pink_petals"
            | "minecraft:wildflowers"
            | "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony" => VegSurviveKind::SupportsVegetation,
            "minecraft:dead_bush" | "minecraft:short_dry_grass" | "minecraft:tall_dry_grass" => {
                VegSurviveKind::SupportsDryVegetation
            }
            "minecraft:azalea" | "minecraft:flowering_azalea" => VegSurviveKind::SupportsAzalea,
            "minecraft:crimson_roots" => VegSurviveKind::SupportsCrimsonRoots,
            "minecraft:warped_roots" => VegSurviveKind::SupportsWarpedRoots,
            "minecraft:nether_sprouts" => VegSurviveKind::SupportsNetherSprouts,
            "minecraft:crimson_fungus" => VegSurviveKind::SupportsCrimsonFungus,
            "minecraft:warped_fungus" => VegSurviveKind::SupportsWarpedFungus,
            "minecraft:brown_mushroom" | "minecraft:red_mushroom" => VegSurviveKind::Mushroom,
            "minecraft:moss_carpet" => VegSurviveKind::MossCarpet,
            "minecraft:pale_moss_carpet" => {
                if s.property("bottom") == Some("true") {
                    VegSurviveKind::PaleMossBottom
                } else {
                    VegSurviveKind::PaleMossTop
                }
            }
            "minecraft:lily_pad" => VegSurviveKind::LilyPad,
            "minecraft:leaf_litter" => VegSurviveKind::LeafLitter,
            "minecraft:spore_blossom" => VegSurviveKind::SporeBlossom,
            "minecraft:fire" => VegSurviveKind::Fire,
            "minecraft:soul_fire" => VegSurviveKind::SoulFire,
            "minecraft:pitcher_crop" | "minecraft:pitcher_plant" => VegSurviveKind::SupportsCrops,
            "minecraft:tall_seagrass" => {
                if s.property("half") == Some("upper") {
                    VegSurviveKind::TallSeagrassUpper
                } else {
                    VegSurviveKind::TallSeagrassLower
                }
            }
            "minecraft:seagrass" => VegSurviveKind::Seagrass,
            "minecraft:small_dripleaf" => {
                if s.property("half") == Some("upper") {
                    VegSurviveKind::SmallDripleafUpper
                } else {
                    VegSurviveKind::SmallDripleafLower
                }
            }
            _ => VegSurviveKind::AlwaysTrue,
        };
    }
    let bits = |t: &str| mc_data::tags::block_bitset(t).unwrap_or(&[]);
    VegSurviveTable {
        kinds: kinds.into_boxed_slice(),
        double_plant_blocks: double_plant_blocks.into_boxed_slice(),
        supports_vegetation: bits("minecraft:supports_vegetation"),
        supports_dry_vegetation: bits("minecraft:supports_dry_vegetation"),
        supports_azalea: bits("minecraft:supports_azalea"),
        supports_crimson_roots: bits("minecraft:supports_crimson_roots"),
        supports_warped_roots: bits("minecraft:supports_warped_roots"),
        supports_nether_sprouts: bits("minecraft:supports_nether_sprouts"),
        supports_crimson_fungus: bits("minecraft:supports_crimson_fungus"),
        supports_warped_fungus: bits("minecraft:supports_warped_fungus"),
        overrides_mushroom_light: bits("minecraft:overrides_mushroom_light_requirement"),
        supports_lily_pad: bits("minecraft:supports_lily_pad"),
        unstable_bottom_center: bits("minecraft:unstable_bottom_center"),
        soul_fire_base: bits("minecraft:soul_fire_base_blocks"),
        supports_crops: bits("minecraft:supports_crops"),
        cannot_support_seagrass: bits("minecraft:cannot_support_seagrass"),
        supports_small_dripleaf: bits("minecraft:supports_small_dripleaf"),
    }
});

#[inline(always)]
fn veg_tag(bits: &[u64], state: BlockState) -> bool {
    mc_data::tags::bitset_contains(bits, state.block().0)
}

fn state_can_survive(state: BlockState, level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let t = &*VEG_SURVIVE_TABLE;
    let kind = t.kinds[state.0 as usize];
    if matches!(kind, VegSurviveKind::AlwaysTrue) {
        return true;
    }
    let below_pos = pos.below(1);
    match kind {
        VegSurviveKind::AlwaysTrue => true,
        VegSurviveKind::SupportsVegetation => {
            veg_tag(t.supports_vegetation, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsDryVegetation => {
            veg_tag(t.supports_dry_vegetation, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsAzalea => {
            veg_tag(t.supports_azalea, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsCrimsonRoots => {
            veg_tag(t.supports_crimson_roots, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsWarpedRoots => {
            veg_tag(t.supports_warped_roots, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsNetherSprouts => {
            veg_tag(t.supports_nether_sprouts, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsCrimsonFungus => {
            veg_tag(t.supports_crimson_fungus, level.get_block_state(below_pos))
        }
        VegSurviveKind::SupportsWarpedFungus => {
            veg_tag(t.supports_warped_fungus, level.get_block_state(below_pos))
        }
        VegSurviveKind::Mushroom => {
            let below = level.get_block_state(below_pos);
            veg_tag(t.overrides_mushroom_light, below)
                || (level.light_initialised_at(pos) && below.physics().solid_render)
        }
        VegSurviveKind::MossCarpet => !level.get_block_state(below_pos).is_air(),
        VegSurviveKind::PaleMossBottom => !level.get_block_state(below_pos).is_air(),
        VegSurviveKind::PaleMossTop => {
            matches!(t.kinds[level.get_block_state(below_pos).0 as usize], VegSurviveKind::PaleMossBottom)
        }
        VegSurviveKind::LilyPad => {
            let block_below = level.get_block_state(below_pos);
            let fluid_below = blocks::fluid_state_of(block_below);
            let fluid_at_pad = level.get_fluid_state(pos);
            (fluid_below.is_water() || veg_tag(t.supports_lily_pad, block_below))
                && fluid_at_pad.is_empty()
        }
        VegSurviveKind::LeafLitter => {
            blocks::is_face_sturdy(level.get_block_state(below_pos), Direction::Up)
        }
        VegSurviveKind::SporeBlossom => {
            let above = level.get_block_state(pos.above(1));
            let can_support_center = !veg_tag(t.unstable_bottom_center, above)
                && blocks::is_face_sturdy(above, Direction::Down);
            can_support_center && !level.get_fluid_state(pos).is_water()
        }
        VegSurviveKind::Fire => {
            blocks::is_face_sturdy(level.get_block_state(below_pos), Direction::Up)
                || is_valid_fire_location(level, pos)
        }
        VegSurviveKind::SoulFire => veg_tag(t.soul_fire_base, level.get_block_state(below_pos)),
        VegSurviveKind::SupportsCrops => {
            veg_tag(t.supports_crops, level.get_block_state(below_pos))
        }
        VegSurviveKind::TallSeagrassUpper => {
            matches!(t.kinds[level.get_block_state(below_pos).0 as usize], VegSurviveKind::TallSeagrassLower)
        }
        VegSurviveKind::TallSeagrassLower => {
            let below = level.get_block_state(below_pos);
            if !blocks::is_face_sturdy(below, Direction::Up)
                || veg_tag(t.cannot_support_seagrass, below)
            {
                return false;
            }
            let at = level.get_block_state(pos);
            blocks::fluid_state_of(at).is_water() && blocks::FluidState::amount_of(at) == 8
        }
        VegSurviveKind::Seagrass => {
            let below = level.get_block_state(below_pos);
            blocks::is_face_sturdy(below, Direction::Up) && !veg_tag(t.cannot_support_seagrass, below)
        }
        VegSurviveKind::SmallDripleafUpper => {
            matches!(t.kinds[level.get_block_state(below_pos).0 as usize], VegSurviveKind::SmallDripleafLower)
        }
        VegSurviveKind::SmallDripleafLower => {
            let below = level.get_block_state(below_pos);
            let at = level.get_block_state(pos);
            let source_at_pos = at.physics().fluid_source && at.physics().waterlogged;
            veg_tag(t.supports_small_dripleaf, below)
                || (source_at_pos && veg_tag(t.supports_vegetation, below))
        }
    }
}

/// `FireBlock.isValidFireLocation` (`FireBlock`).
fn is_valid_fire_location(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    for direction in Direction::VALUES {
        if fire_can_burn(level.get_block_state(pos.relative(direction))) {
            return true;
        }
    }
    false
}

/// `FireBlock.canBurn` (`FireBlock`) = `getIgniteOdds(state) > 0`.
fn fire_can_burn(state: BlockState) -> bool {
    // `FireBlock.getIgniteOdds` (`FireBlock`).
    if state.property("waterlogged") == Some("true") {
        return false;
    }
    fire_ignite_odds_positive(blocks::block_name(state))
}

/// The blocks with a non-zero `igniteOdds` entry from `FireBlock.bootStrap`
/// (`FireBlock`).
fn fire_ignite_odds_positive(name: &str) -> bool {
    matches!(
        name,
        // planks, slabs, fence gates, fences, stairs (5)
        "minecraft:oak_planks"
            | "minecraft:spruce_planks"
            | "minecraft:birch_planks"
            | "minecraft:jungle_planks"
            | "minecraft:acacia_planks"
            | "minecraft:cherry_planks"
            | "minecraft:dark_oak_planks"
            | "minecraft:pale_oak_planks"
            | "minecraft:poplar_planks"
            | "minecraft:mangrove_planks"
            | "minecraft:bamboo_planks"
            | "minecraft:bamboo_mosaic"
            | "minecraft:oak_slab"
            | "minecraft:spruce_slab"
            | "minecraft:birch_slab"
            | "minecraft:jungle_slab"
            | "minecraft:acacia_slab"
            | "minecraft:cherry_slab"
            | "minecraft:dark_oak_slab"
            | "minecraft:pale_oak_slab"
            | "minecraft:poplar_slab"
            | "minecraft:mangrove_slab"
            | "minecraft:bamboo_slab"
            | "minecraft:bamboo_mosaic_slab"
            | "minecraft:oak_fence_gate"
            | "minecraft:spruce_fence_gate"
            | "minecraft:birch_fence_gate"
            | "minecraft:jungle_fence_gate"
            | "minecraft:acacia_fence_gate"
            | "minecraft:cherry_fence_gate"
            | "minecraft:dark_oak_fence_gate"
            | "minecraft:pale_oak_fence_gate"
            | "minecraft:poplar_fence_gate"
            | "minecraft:mangrove_fence_gate"
            | "minecraft:bamboo_fence_gate"
            | "minecraft:oak_fence"
            | "minecraft:spruce_fence"
            | "minecraft:birch_fence"
            | "minecraft:jungle_fence"
            | "minecraft:acacia_fence"
            | "minecraft:cherry_fence"
            | "minecraft:dark_oak_fence"
            | "minecraft:pale_oak_fence"
            | "minecraft:poplar_fence"
            | "minecraft:mangrove_fence"
            | "minecraft:bamboo_fence"
            | "minecraft:oak_stairs"
            | "minecraft:birch_stairs"
            | "minecraft:spruce_stairs"
            | "minecraft:jungle_stairs"
            | "minecraft:acacia_stairs"
            | "minecraft:cherry_stairs"
            | "minecraft:dark_oak_stairs"
            | "minecraft:pale_oak_stairs"
            | "minecraft:poplar_stairs"
            | "minecraft:mangrove_stairs"
            | "minecraft:bamboo_stairs"
            | "minecraft:bamboo_mosaic_stairs"
            // logs, stripped logs, stripped wood, wood, coal block (5)
            | "minecraft:oak_log"
            | "minecraft:spruce_log"
            | "minecraft:birch_log"
            | "minecraft:jungle_log"
            | "minecraft:acacia_log"
            | "minecraft:cherry_log"
            | "minecraft:pale_oak_log"
            | "minecraft:poplar_log"
            | "minecraft:dark_oak_log"
            | "minecraft:mangrove_log"
            | "minecraft:bamboo_block"
            | "minecraft:stripped_oak_log"
            | "minecraft:stripped_spruce_log"
            | "minecraft:stripped_birch_log"
            | "minecraft:stripped_jungle_log"
            | "minecraft:stripped_acacia_log"
            | "minecraft:stripped_cherry_log"
            | "minecraft:stripped_dark_oak_log"
            | "minecraft:stripped_pale_oak_log"
            | "minecraft:stripped_poplar_log"
            | "minecraft:stripped_mangrove_log"
            | "minecraft:stripped_bamboo_block"
            | "minecraft:stripped_oak_wood"
            | "minecraft:stripped_spruce_wood"
            | "minecraft:stripped_birch_wood"
            | "minecraft:stripped_jungle_wood"
            | "minecraft:stripped_acacia_wood"
            | "minecraft:stripped_cherry_wood"
            | "minecraft:stripped_dark_oak_wood"
            | "minecraft:stripped_pale_oak_wood"
            | "minecraft:stripped_poplar_wood"
            | "minecraft:stripped_mangrove_wood"
            | "minecraft:oak_wood"
            | "minecraft:spruce_wood"
            | "minecraft:birch_wood"
            | "minecraft:jungle_wood"
            | "minecraft:acacia_wood"
            | "minecraft:cherry_wood"
            | "minecraft:pale_oak_wood"
            | "minecraft:poplar_wood"
            | "minecraft:dark_oak_wood"
            | "minecraft:mangrove_wood"
            | "minecraft:coal_block"
            | "minecraft:mangrove_roots"
            // leaves, wool, shelves, azalea, dried kelp (30)
            | "minecraft:oak_leaves"
            | "minecraft:spruce_leaves"
            | "minecraft:birch_leaves"
            | "minecraft:jungle_leaves"
            | "minecraft:acacia_leaves"
            | "minecraft:cherry_leaves"
            | "minecraft:dark_oak_leaves"
            | "minecraft:pale_oak_leaves"
            | "minecraft:red_poplar_leaves"
            | "minecraft:orange_poplar_leaves"
            | "minecraft:yellow_poplar_leaves"
            | "minecraft:mangrove_leaves"
            | "minecraft:azalea_leaves"
            | "minecraft:flowering_azalea_leaves"
            | "minecraft:azalea"
            | "minecraft:flowering_azalea"
            | "minecraft:bookshelf"
            | "minecraft:white_wool"
            | "minecraft:orange_wool"
            | "minecraft:magenta_wool"
            | "minecraft:light_blue_wool"
            | "minecraft:yellow_wool"
            | "minecraft:lime_wool"
            | "minecraft:pink_wool"
            | "minecraft:gray_wool"
            | "minecraft:light_gray_wool"
            | "minecraft:cyan_wool"
            | "minecraft:purple_wool"
            | "minecraft:blue_wool"
            | "minecraft:brown_wool"
            | "minecraft:green_wool"
            | "minecraft:red_wool"
            | "minecraft:black_wool"
            | "minecraft:dried_kelp_block"
            | "minecraft:lectern"
            | "minecraft:bee_nest"
            | "minecraft:hanging_roots"
            | "minecraft:acacia_shelf"
            | "minecraft:bamboo_shelf"
            | "minecraft:birch_shelf"
            | "minecraft:cherry_shelf"
            | "minecraft:dark_oak_shelf"
            | "minecraft:jungle_shelf"
            | "minecraft:mangrove_shelf"
            | "minecraft:oak_shelf"
            | "minecraft:pale_oak_shelf"
            | "minecraft:poplar_shelf"
            | "minecraft:spruce_shelf"
            // tnt, vine, target, cave vines, glow lichen (15)
            | "minecraft:tnt"
            | "minecraft:vine"
            | "minecraft:target"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:glow_lichen"
            // plants and flowers (60)
            | "minecraft:short_grass"
            | "minecraft:fern"
            | "minecraft:dead_bush"
            | "minecraft:short_dry_grass"
            | "minecraft:tall_dry_grass"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
            | "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:dandelion"
            | "minecraft:golden_dandelion"
            | "minecraft:poppy"
            | "minecraft:open_eyeblossom"
            | "minecraft:closed_eyeblossom"
            | "minecraft:blue_orchid"
            | "minecraft:allium"
            | "minecraft:azure_bluet"
            | "minecraft:red_tulip"
            | "minecraft:orange_tulip"
            | "minecraft:white_tulip"
            | "minecraft:pink_tulip"
            | "minecraft:oxeye_daisy"
            | "minecraft:cornflower"
            | "minecraft:lily_of_the_valley"
            | "minecraft:torchflower"
            | "minecraft:pitcher_plant"
            | "minecraft:wither_rose"
            | "minecraft:pink_petals"
            | "minecraft:wildflowers"
            | "minecraft:leaf_litter"
            | "minecraft:cactus_flower"
            | "minecraft:hay_block"
            | "minecraft:white_carpet"
            | "minecraft:orange_carpet"
            | "minecraft:magenta_carpet"
            | "minecraft:light_blue_carpet"
            | "minecraft:yellow_carpet"
            | "minecraft:lime_carpet"
            | "minecraft:pink_carpet"
            | "minecraft:gray_carpet"
            | "minecraft:light_gray_carpet"
            | "minecraft:cyan_carpet"
            | "minecraft:purple_carpet"
            | "minecraft:blue_carpet"
            | "minecraft:brown_carpet"
            | "minecraft:green_carpet"
            | "minecraft:red_carpet"
            | "minecraft:black_carpet"
            | "minecraft:bamboo"
            | "minecraft:scaffolding"
            | "minecraft:sweet_berry_bush"
            | "minecraft:spore_blossom"
            | "minecraft:big_dripleaf"
            | "minecraft:big_dripleaf_stem"
            | "minecraft:small_dripleaf"
            | "minecraft:firefly_bush"
            | "minecraft:bush"
            | "minecraft:red_shrub"
            // pale moss (5)
            | "minecraft:pale_moss_block"
            | "minecraft:pale_moss_carpet"
            | "minecraft:pale_hanging_moss"
            | "minecraft:composter"
            | "minecraft:beehive"
    )
}

// ---------------------------------------------------------------------------
// `MossyCarpetBlock` (`MossyCarpetBlock`) — `SimpleBlockFeature` special case
// ---------------------------------------------------------------------------

/// `MossyCarpetBlock.getPropertyForFace` (`MossyCarpetBlock`).
fn wall_side_property(direction: Direction) -> &'static str {
    match direction {
        Direction::North => "north",
        Direction::East => "east",
        Direction::South => "south",
        Direction::West => "west",
        _ => panic!("mossy carpet has no wall side for {direction:?}"),
    }
}

/// `MossyCarpetBlock.canSupportAtFace` (`MossyCarpetBlock`).
fn can_support_at_face(level: &dyn FeatureLevel, pos: BlockPos, direction: Direction) -> bool {
    if direction == Direction::Up {
        false
    } else {
        // `MultifaceBlock.canAttachTo(level, pos, direction)`.
        can_attach_to(level, direction, pos.relative(direction))
    }
}

/// `MossyCarpetBlock.getUpdatedState` (`MossyCarpetBlock`).
fn get_updated_state(
    mut state: BlockState,
    level: &dyn FeatureLevel,
    pos: BlockPos,
    create_sides: bool,
) -> BlockState {
    let mut above_state: Option<BlockState> = None;
    let mut below_state: Option<BlockState> = None;
    let create_sides = create_sides || state.property("bottom") == Some("true");

    for direction in HORIZONTAL_ORDER {
        let property = wall_side_property(direction);
        let existing = state.property(property).unwrap();
        let mut side = if can_support_at_face(level, pos, direction) {
            if create_sides {
                "low"
            } else {
                existing
            }
        } else {
            "none"
        };
        if side == "low" {
            let above = *above_state.get_or_insert_with(|| level.get_block_state(pos.above(1)));
            if blocks::is_block(above, "minecraft:pale_moss_carpet")
                && above.property(property) != Some("none")
                && above.property("bottom") != Some("true")
            {
                side = "tall";
            }
            if state.property("bottom") != Some("true") {
                let below =
                    *below_state.get_or_insert_with(|| level.get_block_state(pos.below(1)));
                if blocks::is_block(below, "minecraft:pale_moss_carpet")
                    && below.property(property) == Some("none")
                {
                    side = "none";
                }
            }
        }
        state = blocks::set_prop(state, property, side);
    }

    state
}

/// `MossyCarpetBlock.hasFaces` (`MossyCarpetBlock`).
fn has_faces(state: BlockState) -> bool {
    if state.property("bottom") == Some("true") {
        return true;
    }
    for direction in HORIZONTAL_ORDER {
        if state.property(wall_side_property(direction)) != Some("none") {
            return true;
        }
    }
    false
}

/// `MossyCarpetBlock.createTopperWithSideChance`
/// (`MossyCarpetBlock`) with `sideSurvivalTest` =
/// `random::nextBoolean`.
fn create_topper_with_side_chance(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    random: &mut dyn crate::feature::Rng,
) -> BlockState {
    let above = pos.above(1);
    let above_previous_state = level.get_block_state(above);
    let is_mossy_carpet_above = blocks::is_block(above_previous_state, "minecraft:pale_moss_carpet");
    if (!is_mossy_carpet_above || above_previous_state.property("bottom") != Some("true"))
        && (is_mossy_carpet_above || blocks::is_replaceable(above_previous_state))
    {
        let no_carpet_base =
            blocks::set_prop(blocks::block("minecraft:pale_moss_carpet"), "bottom", "false");
        let mut above_state = get_updated_state(no_carpet_base, level, above, true);

        for direction in HORIZONTAL_ORDER {
            let property = wall_side_property(direction);
            // `!sideSurvivalTest.getAsBoolean()` — one `nextBoolean` per
            // non-empty side, in `Plane.HORIZONTAL` order.
            if above_state.property(property) != Some("none") && !random.next_boolean() {
                above_state = blocks::set_prop(above_state, property, "none");
            }
        }

        if has_faces(above_state) && above_state != above_previous_state {
            above_state
        } else {
            blocks::block("minecraft:air")
        }
    } else {
        blocks::block("minecraft:air")
    }
}

/// `MossyCarpetBlock.placeAt` (`MossyCarpetBlock`), called as
/// `placeAt(level, origin, level.getRandom(), 2)` (`SimpleBlockFeature`): the topper's side
/// booleans come from the `WorldGenRegion` random (`WorldGenRegion`), not the feature random.
/// A level without a region falls back to the feature random.
fn mossy_carpet_place_at(ctx: &mut FeaturePlaceContext, pos: BlockPos) {
    // `BlockState simpleCarpetLayer = Blocks.PALE_MOSS_CARPET.defaultBlockState()`
    // (`MossyCarpetBlock`).
    let simple_carpet_layer = blocks::block("minecraft:pale_moss_carpet");
    let adjusted_carpet_layer = get_updated_state(simple_carpet_layer, &*ctx.level, pos, true);
    ctx.level.set_block(pos, adjusted_carpet_layer, 2);
    let mut region = ctx.level.region_random().map(|r| *r);
    let topper = match region.as_mut() {
        Some(r) => create_topper_with_side_chance(&*ctx.level, pos, r),
        None => create_topper_with_side_chance(&*ctx.level, pos, &mut *ctx.random),
    };
    if let (Some(r), Some(slot)) = (region, ctx.level.region_random()) {
        *slot = r;
    }
    if !topper.is_air() {
        ctx.level.set_block(pos.above(1), topper, 2);
        let update_bottom_carpet = get_updated_state(adjusted_carpet_layer, &*ctx.level, pos, true);
        ctx.level.set_block(pos, update_bottom_carpet, 2);
    }
}

// ---------------------------------------------------------------------------
// `minecraft:random_neighbor_spread` (new in 26.3)
// ---------------------------------------------------------------------------

/// `RandomNeighborSpreadFeature` (`RandomNeighborSpreadFeature`).
#[derive(Clone, Debug)]
pub struct RandomNeighborSpreadConfiguration {
    /// `block` — a `BlockStateProvider` holder.
    pub block: BlockStateProvider,
    /// `accepted_neighbors` — a `HolderSet<Block>`.
    pub accepted_neighbors: blocks::BlockSet,
    /// `can_replace`.
    pub can_replace: BlockPredicate,
    pub attempts: IntProvider,
    pub xz_offset: IntProvider,
    pub y_offset: IntProvider,
}

impl RandomNeighborSpreadConfiguration {
    /// `RandomNeighborSpreadFeature.CODEC`
    /// (`RandomNeighborSpreadFeature`).
    pub fn parse(v: &Value) -> Self {
        Self {
            block: BlockStateProvider::parse(&v["block"]),
            accepted_neighbors: blocks::BlockSet::parse(&v["accepted_neighbors"]),
            can_replace: BlockPredicate::parse(&v["can_replace"]),
            attempts: IntProvider::parse(&v["attempts"]),
            xz_offset: IntProvider::parse(&v["xz_offset"]),
            y_offset: IntProvider::parse(&v["y_offset"]),
        }
    }
}

/// `RandomNeighborSpreadFeature.place`
/// (`RandomNeighborSpreadFeature`).
pub fn place_random_neighbor_spread(
    ctx: &mut FeaturePlaceContext,
    config: &RandomNeighborSpreadConfiguration,
) -> bool {
    let origin = ctx.origin;
    let state = config
        .block
        .get_state(ctx.level, ctx.random, origin);
    ctx.level.set_block(origin, state, 2);

    let attempts = config.attempts.sample(ctx.random);
    for _ in 0..attempts {
        // The two `xzOffset` samples are drawn in argument order, then
        // `yOffset` between them (`placePos.setWithOffset(origin, xz, y, xz)`).
        let dx = config.xz_offset.sample(ctx.random);
        let dy = config.y_offset.sample(ctx.random);
        let dz = config.xz_offset.sample(ctx.random);
        let place_pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
        if !config.can_replace.test(ctx.level, place_pos) {
            continue;
        }
        let mut neighbours = 0;
        for direction in crate::feature::Direction::VALUES {
            let (dx, dy, dz) = direction.step();
            let neighbor = crate::feature::PosExt::offset(place_pos, dx, dy, dz);
            let neighbor_state = ctx.level.get_block_state(neighbor);
            if config.accepted_neighbors.contains(neighbor_state.block()) {
                neighbours += 1;
            }
            if neighbours > 1 {
                break;
            }
        }
        // Exactly one accepted neighbour, not zero and not several.
        if neighbours == 1 {
            let state = config.block.get_state(ctx.level, ctx.random, place_pos);
            ctx.level.set_block(place_pos, state, 2);
        }
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:single_block_pillar` (new in 26.3)
// ---------------------------------------------------------------------------

/// `SingleBlockPillarFeature` (`SingleBlockPillarFeature`).
#[derive(Clone, Debug)]
pub struct SingleBlockPillarConfiguration {
    pub block: BlockStateProvider,
    pub can_replace: BlockPredicate,
    pub direction: crate::feature::Direction,
    pub chance_to_continue: f32,
    pub cap_feature: Option<crate::feature::config::PlacedRef>,
}

impl SingleBlockPillarConfiguration {
    /// `SingleBlockPillarFeature.CODEC`
    /// (`SingleBlockPillarFeature`).
    pub fn parse(v: &Value) -> Self {
        Self {
            block: BlockStateProvider::parse(&v["block"]),
            // `optionalFieldOf("can_replace", alwaysTrue())`
            can_replace: v
                .get("can_replace")
                .map(BlockPredicate::parse)
                .unwrap_or(BlockPredicate::AlwaysTrue),
            direction: crate::feature::Direction::parse_vertical(
                v["direction"].as_str().unwrap_or("up"),
            ),
            chance_to_continue: v["chance_to_continue"].as_f64().unwrap_or(1.0) as f32,
            cap_feature: v
                .get("cap_feature")
                .map(crate::feature::config::PlacedRef::parse),
        }
    }
}

/// `SingleBlockPillarFeature.place` (`SingleBlockPillarFeature`).
pub fn place_single_block_pillar(
    ctx: &mut FeaturePlaceContext,
    config: &SingleBlockPillarConfiguration,
) -> bool {
    let mut pos = ctx.origin;
    let (dx, dy, dz) = config.direction.step();
    while config.can_replace.test(ctx.level, pos)
        && ctx.random.next_float() < config.chance_to_continue
        && !ctx.level.is_outside_build_height(pos.y)
    {
        let state = config.block.get_state(ctx.level, ctx.random, pos);
        ctx.level.set_block(pos, state, 2);
        pos = crate::feature::PosExt::offset(pos, dx, dy, dz);
    }
    // Back up onto the last block actually placed.
    let (dx, dy, dz) = config.direction.opposite().step();
    pos = crate::feature::PosExt::offset(pos, dx, dy, dz);
    if let Some(cap) = &config.cap_feature {
        let _ = cap.get(ctx.registry).place(ctx.level, ctx.worldgen, ctx.registry, ctx.random, pos);
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:projected_random_patchy_square` (new in 26.3)
// ---------------------------------------------------------------------------

/// `ProjectedRandomPatchySquare`
/// (`ProjectedRandomPatchySquare`).
#[derive(Clone, Debug)]
pub struct ProjectedRandomPatchySquareConfiguration {
    pub block: BlockStateProvider,
    pub project_through: BlockPredicate,
    pub size: IntProvider,
    pub max_projection_height: i32,
}

impl ProjectedRandomPatchySquareConfiguration {
    /// `ProjectedRandomPatchySquare.CODEC`
    /// (`ProjectedRandomPatchySquare`).
    pub fn parse(v: &Value) -> Self {
        Self {
            block: BlockStateProvider::parse(&v["block"]),
            project_through: BlockPredicate::parse(&v["project_through"]),
            size: IntProvider::parse(&v["size"]),
            max_projection_height: v["max_projection_height"].as_i64().unwrap_or(0) as i32,
        }
    }
}

/// `ProjectedRandomPatchySquare.place`
/// (`ProjectedRandomPatchySquare`).
pub fn place_projected_random_patchy_square(
    ctx: &mut FeaturePlaceContext,
    config: &ProjectedRandomPatchySquareConfiguration,
) -> bool {
    let size = config.size.sample(ctx.random);
    let bound = size.wrapping_mul(size).wrapping_add(1);
    for dx in -size..=size {
        for dz in -size..=size {
            let probability = dx.wrapping_abs().wrapping_mul(dz.wrapping_abs());
            if ctx.random.next_int_bound(bound) < bound - probability {
                let mut base = crate::feature::PosExt::offset(ctx.origin, dx, 0, dz);
                let mut drop = config.max_projection_height;
                loop {
                    let below = crate::feature::PosExt::offset(base, 0, -1, 0);
                    if !config.project_through.test(ctx.level, below) {
                        break;
                    }
                    base = below;
                    drop -= 1;
                    if drop <= 0 {
                        break;
                    }
                }
                if let Some(state) = config.block.get_optional_state(ctx.level, ctx.random, base) {
                    ctx.level.set_block(base, state, 2);
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:stepped_column_cluster` (new in 26.3)
// ---------------------------------------------------------------------------

/// `SteppedColumnClusterFeature` (`SteppedColumnClusterFeature`).
#[derive(Clone, Debug)]
pub struct SteppedColumnClusterConfiguration {
    pub block: BlockStateProvider,
    pub continue_through: BlockPredicate,
    pub can_replace: BlockPredicate,
    pub cannot_place_on: blocks::BlockSet,
    pub cluster_reach: IntProvider,
    pub column_count: IntProvider,
    pub column_reach: IntProvider,
    pub height: IntProvider,
}

impl SteppedColumnClusterConfiguration {
    /// `SteppedColumnClusterFeature.CODEC`
    /// (`SteppedColumnClusterFeature`).
    pub fn parse(v: &Value) -> Self {
        Self {
            block: BlockStateProvider::parse(&v["block"]),
            continue_through: BlockPredicate::parse(&v["continue_through"]),
            can_replace: BlockPredicate::parse(&v["can_replace"]),
            cannot_place_on: blocks::BlockSet::parse(&v["cannot_place_on"]),
            cluster_reach: IntProvider::parse(&v["cluster_reach"]),
            column_count: IntProvider::parse(&v["column_count"]),
            column_reach: IntProvider::parse(&v["column_reach"]),
            height: IntProvider::parse(&v["height"]),
        }
    }
}

/// `SteppedColumnClusterFeature.place`
/// (`SteppedColumnClusterFeature`).
pub fn place_stepped_column_cluster(
    ctx: &mut FeaturePlaceContext,
    config: &SteppedColumnClusterConfiguration,
) -> bool {
    if !stepped_can_place_at(ctx, config, ctx.origin) {
        return false;
    }
    let column_height = config.height.sample(ctx.random);
    let cluster_reach = column_height.min(config.cluster_reach.sample(ctx.random));
    let count = config.column_count.sample(ctx.random);
    let mut placed = false;
    // `BlockPos.randomBetweenClosed(random, count, x-r, y, z-r, x+r, y, z+r)`:
    // the y range is a single value, so one `nextInt(1)` is still drawn.
    for _ in 0..count {
        let pos = BlockPos::new(
            ctx.origin.x - cluster_reach + ctx.random.next_int_bound(2 * cluster_reach + 1),
            ctx.origin.y + ctx.random.next_int_bound(1),
            ctx.origin.z - cluster_reach + ctx.random.next_int_bound(2 * cluster_reach + 1),
        );
        let dist = pos.x.wrapping_sub(ctx.origin.x).wrapping_abs()
            + pos.y.wrapping_sub(ctx.origin.y).wrapping_abs()
            + pos.z.wrapping_sub(ctx.origin.z).wrapping_abs();
        let blocks_to_place_y = column_height - dist;
        if blocks_to_place_y >= 0 {
            let reach = config.column_reach.sample(ctx.random);
            placed |= stepped_place_column(ctx, config, pos, blocks_to_place_y, reach);
        }
    }
    placed
}

fn stepped_can_place_at(
    ctx: &FeaturePlaceContext,
    config: &SteppedColumnClusterConfiguration,
    cursor: BlockPos,
) -> bool {
    if !config.can_replace.test(ctx.level, cursor) {
        return false;
    }
    let below = crate::feature::PosExt::offset(cursor, 0, -1, 0);
    let state = ctx.level.get_block_state(below);
    !state.is_air() && !config.cannot_place_on.contains(state.block())
}

fn stepped_place_column(
    ctx: &mut FeaturePlaceContext,
    config: &SteppedColumnClusterConfiguration,
    origin: BlockPos,
    column_height: i32,
    reach: i32,
) -> bool {
    let mut placed_any = false;
    // `BlockPos.betweenClosed` (`BlockPos`): x varies fastest, z slowest.
    for dz in -reach..=reach {
        for dx in -reach..=reach {
            let pos = crate::feature::PosExt::offset(origin, dx, 0, dz);
            let step_limit = dx.wrapping_abs() + dz.wrapping_abs();
            let found = if config.can_replace.test(ctx.level, pos) {
                stepped_find_surface(ctx, config, pos, step_limit)
            } else {
                stepped_find_air(ctx, config, pos, step_limit)
            };
            let Some(column_pos) = found else { continue };
            let mut blocks_y = column_height - step_limit / 2;
            let mut cursor = column_pos;
            while blocks_y >= 0 {
                if config.can_replace.test(ctx.level, cursor) {
                    let state = config.block.get_state(ctx.level, ctx.random, cursor);
                    ctx.level.set_block(cursor, state, 2);
                    cursor = crate::feature::PosExt::offset(cursor, 0, 1, 0);
                    placed_any = true;
                } else {
                    if !config.continue_through.test(ctx.level, cursor) {
                        break;
                    }
                    cursor = crate::feature::PosExt::offset(cursor, 0, 1, 0);
                }
                blocks_y -= 1;
            }
        }
    }
    placed_any
}

fn stepped_find_surface(
    ctx: &FeaturePlaceContext,
    config: &SteppedColumnClusterConfiguration,
    cursor: BlockPos,
    limit: i32,
) -> Option<BlockPos> {
    let mut cursor = cursor;
    let mut limit = limit;
    let min_y = ctx.level.min_y();
    while cursor.y > min_y + 1 && limit > 0 {
        limit -= 1;
        if stepped_can_place_at(ctx, config, cursor) {
            return Some(cursor);
        }
        cursor = crate::feature::PosExt::offset(cursor, 0, -1, 0);
    }
    None
}

fn stepped_find_air(
    ctx: &FeaturePlaceContext,
    config: &SteppedColumnClusterConfiguration,
    cursor: BlockPos,
    limit: i32,
) -> Option<BlockPos> {
    // `SteppedColumnClusterFeature.findAir`
    // (`SteppedColumnClusterFeature`): the first air block above
    // `cursor`, or `None` on `cannotPlaceOn` — no `canPlaceAt` check.
    let mut cursor = cursor;
    let mut limit = limit;
    let max_y = ctx.level.min_y() + ctx.level.height() - 1;
    while cursor.y <= max_y && limit > 0 {
        limit -= 1;
        let state = ctx.level.get_block_state(cursor);
        if config.cannot_place_on.contains(state.block()) {
            return None;
        }
        if state.is_air() {
            return Some(cursor);
        }
        cursor = crate::feature::PosExt::offset(cursor, 0, 1, 0);
    }
    None
}
