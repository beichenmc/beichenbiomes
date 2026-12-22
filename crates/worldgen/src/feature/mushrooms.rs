//! `feature/AbstractHugeMushroomFeature`, `HugeRedMushroomFeature`,
//! `HugeBrownMushroomFeature`, `HugeFungusFeature`,
//! `BlockBlobFeature`, `GlowstoneFeature`, `BlueIceFeature` and
//! their `configurations/` records, plus the
//! `WeepingVinesFeature.placeWeepingVinesColumn` helper the huge-fungus hat
//! weeps with (`GlowstoneFeature`/`BlueIceFeature` take a
//! `NoneFeatureConfiguration`, so they get no config struct).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{
    self, is_block, is_in_tag, is_replaceable, set_props, state_from_json,
};
use crate::feature::predicates::BlockPredicate;
use crate::feature::states::BlockStateProvider;
use crate::feature::{next_int_between, Direction, FeaturePlaceContext, PosExt, Rng};

// ---------------------------------------------------------------------------
// Configurations
// ---------------------------------------------------------------------------

/// `HugeMushroomFeatureConfiguration`
/// (`HugeMushroomFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct HugeMushroomFeatureConfiguration {
    pub cap_provider: BlockStateProvider,
    pub stem_provider: BlockStateProvider,
    pub foliage_radius: i32,
    pub can_place_on: BlockPredicate,
}

impl HugeMushroomFeatureConfiguration {
    /// `HugeMushroomFeatureConfiguration.CODEC`
    /// (`HugeMushroomFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            cap_provider: BlockStateProvider::parse(&v["cap_provider"]),
            stem_provider: BlockStateProvider::parse(&v["stem_provider"]),
            // `Codec.INT.fieldOf("foliage_radius").orElse(2)`.
            foliage_radius: v["foliage_radius"].as_i64().unwrap_or(2) as i32,
            can_place_on: BlockPredicate::parse(&v["can_place_on"]),
        }
    }
}

/// `HugeFungusConfiguration` (`HugeFungusConfiguration`).
#[derive(Clone, Debug)]
pub struct HugeFungusConfiguration {
    pub valid_base_state: BlockState,
    pub stem_state: BlockState,
    pub hat_state: BlockState,
    pub decor_state: BlockState,
    /// `replaceable_blocks` — a `BlockPredicate` in this version
    /// (`HugeFungusConfiguration`).
    pub replaceable_blocks: BlockPredicate,
    pub planted: bool,
}

impl HugeFungusConfiguration {
    /// `HugeFungusConfiguration.CODEC`
    /// (`HugeFungusConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            valid_base_state: state_from_json(&v["valid_base_block"]),
            stem_state: state_from_json(&v["stem_state"]),
            hat_state: state_from_json(&v["hat_state"]),
            decor_state: state_from_json(&v["decor_state"]),
            replaceable_blocks: BlockPredicate::parse(&v["replaceable_blocks"]),
            // `Codec.BOOL.fieldOf("planted").orElse(false)`.
            planted: v["planted"].as_bool().unwrap_or(false),
        }
    }
}

/// `BlockBlobConfiguration` (`BlockBlobConfiguration`).
#[derive(Clone, Debug)]
pub struct BlockBlobConfiguration {
    pub state: BlockState,
    pub can_place_on: BlockPredicate,
}

impl BlockBlobConfiguration {
    /// `BlockBlobConfiguration.CODEC` (`BlockBlobConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            state: state_from_json(&v["state"]),
            can_place_on: BlockPredicate::parse(&v["can_place_on"]),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// `BooleanProperty` value string for `StateHolder.setValue`.
#[inline]
fn bool_str(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// `state.hasProperty(HugeMushroomBlock.WEST/EAST/NORTH/SOUTH)`
/// (`HugeBrownMushroomFeature`).
fn has_west_east_north_south(state: BlockState) -> bool {
    state.property("west").is_some()
        && state.property("east").is_some()
        && state.property("north").is_some()
        && state.property("south").is_some()
}

/// `state.hasProperty(HugeMushroomBlock.WEST/EAST/NORTH/SOUTH/UP)`
/// (`HugeRedMushroomFeature`).
fn has_west_east_north_south_up(state: BlockState) -> bool {
    has_west_east_north_south(state) && state.property("up").is_some()
}

// ---------------------------------------------------------------------------
// `minecraft:huge_red_mushroom` / `minecraft:huge_brown_mushroom` caps
// (`AbstractHugeMushroomFeature` subclass split)
// ---------------------------------------------------------------------------

/// `MushroomKind` picks the two abstract hooks
/// `getTreeRadiusForHeight` / `makeCap`
/// (`AbstractHugeMushroomFeature`).
#[derive(Clone, Copy)]
enum MushroomKind {
    Red,
    Brown,
}

impl MushroomKind {
    /// `HugeRedMushroomFeature.getTreeRadiusForHeight`
    /// (`HugeRedMushroomFeature`) /
    /// `HugeBrownMushroomFeature.getTreeRadiusForHeight`
    /// (`HugeBrownMushroomFeature`) — the `trunkHeight` parameter
    /// is unused by both and dropped here.
    fn radius_for_height(self, tree_height: i32, leaf_radius: i32, yo: i32) -> i32 {
        match self {
            MushroomKind::Red => {
                let mut radius = 0;
                if yo < tree_height && yo >= tree_height - 3 {
                    radius = leaf_radius;
                } else if yo == tree_height {
                    radius = leaf_radius;
                }
                radius
            }
            MushroomKind::Brown => {
                if yo <= 3 {
                    0
                } else {
                    leaf_radius
                }
            }
        }
    }
}

/// `AbstractHugeMushroomFeature.getTreeHeight`
/// (`AbstractHugeMushroomFeature`).
fn get_tree_height(random: &mut dyn Rng) -> i32 {
    let mut tree_height = random.next_int_bound(3) + 4;
    if random.next_int_bound(12) == 0 {
        tree_height *= 2;
    }
    tree_height
}

/// `AbstractHugeMushroomFeature.placeMushroomBlock`
/// (`AbstractHugeMushroomFeature`).
fn place_mushroom_block(ctx: &mut FeaturePlaceContext, pos: BlockPos, new_state: BlockState) {
    let current_state = ctx.get_block_state(pos);
    if current_state.is_air() || is_in_tag(current_state, "minecraft:replaceable_by_mushrooms") {
        // `this.setBlock(level, blockPos, newState)` → `setBlock(pos, state, 3)`
        // (`AbstractHugeMushroomFeature`, `Feature`).
        ctx.set_block(pos, new_state);
    }
}

/// `AbstractHugeMushroomFeature.placeTrunk`
/// (`AbstractHugeMushroomFeature`).
fn place_trunk(
    ctx: &mut FeaturePlaceContext,
    origin: BlockPos,
    config: &HugeMushroomFeatureConfiguration,
    tree_height: i32,
) {
    for dy in 0..tree_height {
        // `blockPos.set(origin).move(Direction.UP, dy)`
        // (`AbstractHugeMushroomFeature`).
        let block_pos = origin.offset(0, dy, 0);
        // `config.stemProvider().getState(level, random, origin)` — the
        // provider is sampled at `origin`, not at the trunk position
        // (`AbstractHugeMushroomFeature`).
        let state = config.stem_provider.get_state(ctx.level, ctx.random, origin);
        place_mushroom_block(ctx, block_pos, state);
    }
}

/// `AbstractHugeMushroomFeature.isValidPosition`
/// (`AbstractHugeMushroomFeature`).
fn is_valid_position(
    ctx: &mut FeaturePlaceContext,
    origin: BlockPos,
    tree_height: i32,
    config: &HugeMushroomFeatureConfiguration,
    kind: MushroomKind,
) -> bool {
    let y = origin.y;
    // `level.getMaxY()` is `getMinY() + getHeight() - 1`
    // (`LevelHeightAccessor`).
    let max_y = ctx.level.min_y() + ctx.level.height() - 1;
    if y >= ctx.level.min_y() + 1 && y + tree_height + 1 <= max_y {
        if !config.can_place_on.test(ctx.level, origin.below(1)) {
            return false;
        }

        for dy in 0..=tree_height {
            // `this.getTreeRadiusForHeight(-1, -1, config.foliageRadius(), dy)`
            // (`AbstractHugeMushroomFeature`).
            let radius = kind.radius_for_height(-1, config.foliage_radius, dy);

            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    let state = ctx.get_block_state(origin.offset(dx, dy, dz));
                    if !state.is_air() && !is_in_tag(state, "minecraft:leaves") {
                        return false;
                    }
                }
            }
        }

        true
    } else {
        false
    }
}

/// `AbstractHugeMushroomFeature.place`
/// (`AbstractHugeMushroomFeature`); the subclasses only supply the
/// two abstract hooks.
fn place_abstract_huge_mushroom(
    ctx: &mut FeaturePlaceContext,
    config: &HugeMushroomFeatureConfiguration,
    kind: MushroomKind,
) -> bool {
    let origin = ctx.origin;
    let tree_height = get_tree_height(ctx.random);
    if !is_valid_position(ctx, origin, tree_height, config, kind) {
        return false;
    }

    match kind {
        MushroomKind::Red => make_red_cap(ctx, config, tree_height),
        MushroomKind::Brown => make_brown_cap(ctx, config, tree_height),
    }
    place_trunk(ctx, origin, config, tree_height);
    true
}

/// `HugeRedMushroomFeature.makeCap` (`HugeRedMushroomFeature`).
fn make_red_cap(
    ctx: &mut FeaturePlaceContext,
    config: &HugeMushroomFeatureConfiguration,
    tree_height: i32,
) {
    let origin = ctx.origin;
    for dy in tree_height - 3..=tree_height {
        let radius = if dy < tree_height {
            config.foliage_radius
        } else {
            config.foliage_radius - 1
        };
        let center = config.foliage_radius - 2;

        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let min_x = dx == -radius;
                let max_x = dx == radius;
                let min_z = dz == -radius;
                let max_z = dz == radius;
                let x_edge = min_x || max_x;
                let z_edge = min_z || max_z;
                if dy >= tree_height || x_edge != z_edge {
                    let block_pos = origin.offset(dx, dy, dz);
                    // `config.capProvider().getState(level, random, origin)`
                    // (`HugeRedMushroomFeature`).
                    let state = config.cap_provider.get_state(ctx.level, ctx.random, origin);
                    // `HugeMushroomBlock.UP/WEST/EAST/NORTH/SOUTH` set
                    // (`HugeRedMushroomFeature`); states without
                    // those properties are left as the provider made them.
                    let state = if has_west_east_north_south_up(state) {
                        set_props(
                            state,
                            &[
                                ("up", bool_str(dy >= tree_height - 1)),
                                ("west", bool_str(dx < -center)),
                                ("east", bool_str(dx > center)),
                                ("north", bool_str(dz < -center)),
                                ("south", bool_str(dz > center)),
                            ],
                        )
                    } else {
                        state
                    };

                    place_mushroom_block(ctx, block_pos, state);
                }
            }
        }
    }
}

/// `HugeBrownMushroomFeature.makeCap` (`HugeBrownMushroomFeature`).
fn make_brown_cap(
    ctx: &mut FeaturePlaceContext,
    config: &HugeMushroomFeatureConfiguration,
    tree_height: i32,
) {
    let origin = ctx.origin;
    let radius = config.foliage_radius;

    for dx in -radius..=radius {
        for dz in -radius..=radius {
            let min_x = dx == -radius;
            let max_x = dx == radius;
            let min_z = dz == -radius;
            let max_z = dz == radius;
            let x_edge = min_x || max_x;
            let z_edge = min_z || max_z;
            if !x_edge || !z_edge {
                let block_pos = origin.offset(dx, tree_height, dz);
                let west = min_x || z_edge && dx == 1 - radius;
                let east = max_x || z_edge && dx == radius - 1;
                let north = min_z || x_edge && dz == 1 - radius;
                let south = max_z || x_edge && dz == radius - 1;
                // `config.capProvider().getState(level, random, origin)`
                // (`HugeBrownMushroomFeature`).
                let state = config.cap_provider.get_state(ctx.level, ctx.random, origin);
                // `HugeMushroomBlock.WEST/EAST/NORTH/SOUTH` set
                // (`HugeBrownMushroomFeature`).
                let state = if has_west_east_north_south(state) {
                    set_props(
                        state,
                        &[
                            ("west", bool_str(west)),
                            ("east", bool_str(east)),
                            ("north", bool_str(north)),
                            ("south", bool_str(south)),
                        ],
                    )
                } else {
                    state
                };

                place_mushroom_block(ctx, block_pos, state);
            }
        }
    }
}

/// `HugeRedMushroomFeature.place` — the inherited
/// `AbstractHugeMushroomFeature.place` with the red cap hooks
/// (`HugeRedMushroomFeature`).
pub fn place_huge_red_mushroom(
    ctx: &mut FeaturePlaceContext,
    config: &HugeMushroomFeatureConfiguration,
) -> bool {
    place_abstract_huge_mushroom(ctx, config, MushroomKind::Red)
}

/// `HugeBrownMushroomFeature.place` — the inherited
/// `AbstractHugeMushroomFeature.place` with the brown cap hooks
/// (`HugeBrownMushroomFeature`).
pub fn place_huge_brown_mushroom(
    ctx: &mut FeaturePlaceContext,
    config: &HugeMushroomFeatureConfiguration,
) -> bool {
    place_abstract_huge_mushroom(ctx, config, MushroomKind::Brown)
}

// ---------------------------------------------------------------------------
// `minecraft:huge_fungus`
// ---------------------------------------------------------------------------

/// `HugeFungusFeature.isReplaceable` (`HugeFungusFeature`).
fn is_replaceable_fungus(
    ctx: &mut FeaturePlaceContext,
    pos: BlockPos,
    config: &HugeFungusConfiguration,
    check_non_replaceable_plants: bool,
) -> bool {
    if is_replaceable(ctx.get_block_state(pos)) {
        true
    } else {
        check_non_replaceable_plants && config.replaceable_blocks.test(ctx.level, pos)
    }
}

/// `HugeFungusFeature.place` (`HugeFungusFeature`).
pub fn place_huge_fungus(ctx: &mut FeaturePlaceContext, config: &HugeFungusConfiguration) -> bool {
    let origin = ctx.origin;
    // `Block allowedBaseBlock = config.validBaseState.getBlock(); BlockPos
    // newOrigin = null; if (belowState.is(allowedBaseBlock)) newOrigin =
    // origin; if (newOrigin == null) return false;`
    // (`HugeFungusFeature`).
    let below_state = ctx.get_block_state(origin.below(1));
    if below_state.block() != config.valid_base_state.block() {
        return false;
    }
    let new_origin = origin;

    let mut total_height = next_int_between(ctx.random, 4, 13);
    if ctx.random.next_int_bound(12) == 0 {
        total_height *= 2;
    }

    if !config.planted {
        // `chunkGenerator.getGenDepth()` (`HugeFungusFeature`) — the
        // context's worldgen depth is the `WorldGenerationContext` height
        // (`WorldGenerationContext`), which equals the generator depth
        // for the vanilla dimension settings.
        if new_origin.y + total_height + 1 >= ctx.worldgen.gen_depth {
            return false;
        }
    }

    // `boolean isHuge = !config.planted && random.nextFloat() < 0.06F`
    // (`HugeFungusFeature`, `HUGE_PROBABILITY` is 0.06F).
    let is_huge = !config.planted && ctx.random.next_float() < 0.06f32;
    // `level.setBlock(origin, Blocks.AIR.defaultBlockState(), 260)` —
    // `Block.UPDATE_NONE` (`HugeFungusFeature`, `Block`).
    ctx.level.set_block(origin, blocks::block("minecraft:air"), 260);
    place_stem(ctx, config, new_origin, total_height, is_huge);
    place_hat(ctx, config, new_origin, total_height, is_huge);
    true
}

/// `HugeFungusFeature.placeStem` (`HugeFungusFeature`).
fn place_stem(
    ctx: &mut FeaturePlaceContext,
    config: &HugeFungusConfiguration,
    surface_origin: BlockPos,
    total_height: i32,
    is_huge: bool,
) {
    let stem = config.stem_state;
    let stem_radius = if is_huge { 1 } else { 0 };

    for dx in -stem_radius..=stem_radius {
        for dz in -stem_radius..=stem_radius {
            // `isHuge && Mth.abs(dx) == stemRadius && Mth.abs(dz) == stemRadius`
            // (`HugeFungusFeature`).
            let corner_of_huge_stem =
                is_huge && (dx as i32).abs() == stem_radius && (dz as i32).abs() == stem_radius;

            for dy in 0..total_height {
                let block_pos = surface_origin.offset(dx, dy, dz);
                if is_replaceable_fungus(ctx, block_pos, config, true) {
                    if config.planted {
                        if !ctx.get_block_state(block_pos.below(1)).is_air() {
                            // `level.destroyBlock(blockPos, true)`
                            // (`HugeFungusFeature`): drop entities do
                            // not exist during worldgen, so the proto-chunk
                            // equivalent is the removal itself.
                            ctx.level.set_block(block_pos, blocks::block("minecraft:air"), 3);
                        }

                        // `level.setBlock(blockPos, stem, 3)`
                        // (`HugeFungusFeature`).
                        ctx.level.set_block(block_pos, stem, 3);
                    } else if corner_of_huge_stem {
                        if ctx.random.next_float() < 0.1f32 {
                            ctx.set_block(block_pos, stem);
                        }
                    } else {
                        ctx.set_block(block_pos, stem);
                    }
                }
            }
        }
    }
}

/// `HugeFungusFeature.placeHat` (`HugeFungusFeature`).
fn place_hat(
    ctx: &mut FeaturePlaceContext,
    config: &HugeFungusConfiguration,
    surface_origin: BlockPos,
    total_height: i32,
    is_huge: bool,
) {
    // `config.hatState.is(Blocks.NETHER_WART_BLOCK)`
    // (`HugeFungusFeature`).
    let place_vines = is_block(config.hat_state, "minecraft:nether_wart_block");
    // `Math.min(random.nextInt(1 + totalHeight / 3) + 5, totalHeight)`
    // (`HugeFungusFeature`).
    let hat_height = (ctx.random.next_int_bound(1 + total_height / 3) + 5).min(total_height);
    let hat_start_y = total_height - hat_height;

    for dy in hat_start_y..=total_height {
        // `dy < totalHeight - random.nextInt(3) ? 2 : 1` — the `nextInt(3)`
        // runs once per `dy` iteration (`HugeFungusFeature`).
        let mut radius = if dy < total_height - ctx.random.next_int_bound(3) {
            2
        } else {
            1
        };
        if hat_height > 8 && dy < hat_start_y + 4 {
            radius = 3;
        }

        if is_huge {
            radius += 1;
        }

        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let is_edge_x = dx == -radius || dx == radius;
                let is_edge_z = dz == -radius || dz == radius;
                let inside = !is_edge_x && !is_edge_z && dy != total_height;
                let corner = is_edge_x && is_edge_z;
                let is_hat_bottom = dy < hat_start_y + 3;
                let block_pos = surface_origin.offset(dx, dy, dz);
                if is_replaceable_fungus(ctx, block_pos, config, false) {
                    if config.planted && !ctx.get_block_state(block_pos.below(1)).is_air() {
                        // `level.destroyBlock(blockPos, true)`
                        // (`HugeFungusFeature`), as in `placeStem`.
                        ctx.level.set_block(block_pos, blocks::block("minecraft:air"), 3);
                    }

                    if is_hat_bottom {
                        if !inside {
                            place_hat_drop_block(ctx, block_pos, config.hat_state, place_vines);
                        }
                    } else if inside {
                        place_hat_block(
                            ctx,
                            config,
                            block_pos,
                            0.1f32,
                            0.2f32,
                            if place_vines { 0.1f32 } else { 0.0f32 },
                        );
                    } else if corner {
                        place_hat_block(
                            ctx,
                            config,
                            block_pos,
                            0.01f32,
                            0.7f32,
                            if place_vines { 0.083f32 } else { 0.0f32 },
                        );
                    } else {
                        place_hat_block(
                            ctx,
                            config,
                            block_pos,
                            5.0e-4f32,
                            0.98f32,
                            if place_vines { 0.07f32 } else { 0.0f32 },
                        );
                    }
                }
            }
        }
    }
}

/// `HugeFungusFeature.placeHatBlock` (`HugeFungusFeature`).
fn place_hat_block(
    ctx: &mut FeaturePlaceContext,
    config: &HugeFungusConfiguration,
    block_pos: BlockPos,
    decor_block_probability: f32,
    hat_block_probability: f32,
    vines_probability: f32,
) {
    if ctx.random.next_float() < decor_block_probability {
        ctx.set_block(block_pos, config.decor_state);
    } else if ctx.random.next_float() < hat_block_probability {
        ctx.set_block(block_pos, config.hat_state);
        if ctx.random.next_float() < vines_probability {
            try_place_weeping_vines(block_pos, ctx);
        }
    }
}

/// `HugeFungusFeature.placeHatDropBlock` (`HugeFungusFeature`).
fn place_hat_drop_block(
    ctx: &mut FeaturePlaceContext,
    block_pos: BlockPos,
    hat_state: BlockState,
    place_vines: bool,
) {
    if ctx.get_block_state(block_pos.below(1)).block() == hat_state.block() {
        ctx.set_block(block_pos, hat_state);
    } else if ctx.random.next_float() < 0.15f32 {
        ctx.set_block(block_pos, hat_state);
        if place_vines && ctx.random.next_int_bound(11) == 0 {
            try_place_weeping_vines(block_pos, ctx);
        }
    }
}

/// `HugeFungusFeature.tryPlaceWeepingVines`
/// (`HugeFungusFeature`).
fn try_place_weeping_vines(hat_block_pos: BlockPos, ctx: &mut FeaturePlaceContext) {
    // `hatBlockPos.mutable().move(Direction.DOWN)`
    // (`HugeFungusFeature`).
    let place_pos = hat_block_pos.below(1);
    // `level.isEmptyBlock(placePos)` (`LevelReader`).
    if ctx.get_block_state(place_pos).is_air() {
        let mut goal_vine_height = next_int_between(ctx.random, 1, 5);
        if ctx.random.next_int_bound(7) == 0 {
            goal_vine_height *= 2;
        }

        // `WeepingVinesFeature.placeWeepingVinesColumn(level, random,
        // placePos, goalVineHeight, 23, 25)`
        // (`HugeFungusFeature`).
        place_weeping_vines_column(ctx, place_pos, goal_vine_height, 23, 25);
    }
}

/// `WeepingVinesFeature.placeWeepingVinesColumn`
/// (`WeepingVinesFeature`) — the only worldgen caller in scope is
/// the huge-fungus hat, so the helper is private to this module.
fn place_weeping_vines_column(
    ctx: &mut FeaturePlaceContext,
    place_pos: BlockPos,
    total_height: i32,
    min_age: i32,
    max_age: i32,
) {
    let mut pos = place_pos;
    for height in 0..=total_height {
        if ctx.get_block_state(pos).is_air() {
            if height == total_height || !ctx.get_block_state(pos.below(1)).is_air() {
                // `Blocks.WEEPING_VINES.defaultBlockState().setValue(
                // GrowingPlantHeadBlock.AGE, Mth.nextInt(random, minAge,
                // maxAge))` — `AGE` is the `age` property (0..25)
                // (`WeepingVinesFeature`).
                let state = crate::feature::blocks::set_prop(
                    blocks::block("minecraft:weeping_vines"),
                    "age",
                    &next_int_between(ctx.random, min_age, max_age).to_string(),
                );
                ctx.level.set_block(pos, state, 2);
                break;
            }

            // `Blocks.WEEPING_VINES_PLANT.defaultBlockState()`
            // (`WeepingVinesFeature`).
            ctx.level
                .set_block(pos, blocks::block("minecraft:weeping_vines_plant"), 2);
        }

        // `placePos.move(Direction.DOWN)` (`WeepingVinesFeature`).
        pos = pos.below(1);
    }
}

// ---------------------------------------------------------------------------
// `minecraft:block_blob`
// ---------------------------------------------------------------------------

/// `BlockBlobFeature.place` (`BlockBlobFeature`).
pub fn place_block_blob(ctx: &mut FeaturePlaceContext, config: &BlockBlobConfiguration) -> bool {
    let mut origin = ctx.origin;

    while origin.y > ctx.level.min_y() + 3 && !config.can_place_on.test(ctx.level, origin.below(1)) {
        origin = origin.below(1);
    }

    if origin.y <= ctx.level.min_y() + 3 {
        return false;
    }

    for _ in 0..3 {
        let xr = ctx.random.next_int_bound(2);
        let yr = ctx.random.next_int_bound(2);
        let zr = ctx.random.next_int_bound(2);
        // `float tr = (xr + yr + zr) * 0.333F + 0.5F` stays in `f32`, and
        // `tr * tr` is a `float` product widened to `double` for the
        // comparison (`BlockBlobFeature`).
        let tr = (xr + yr + zr) as f32 * 0.333f32 + 0.5f32;
        let tr_sqr = (tr * tr) as f64;

        // `BlockPos.betweenClosed(a, b)`: bounds normalized min/max per axis
        // (`BlockPos`), iterated x fastest, then y, then z
        // (`BlockPos`).
        for z in origin.z - zr..=origin.z + zr {
            for y in origin.y - yr..=origin.y + yr {
                for x in origin.x - xr..=origin.x + xr {
                    // `blockPos.distSqr(origin)` is `distToLowCornerSqr`
                    // (`Vec3i`).
                    let dx = (x - origin.x) as f64;
                    let dy = (y - origin.y) as f64;
                    let dz = (z - origin.z) as f64;
                    if dx * dx + dy * dy + dz * dz <= tr_sqr {
                        // `level.setBlock(blockPos, config.state(), 3)`
                        // (`BlockBlobFeature`).
                        ctx.level.set_block(BlockPos::new(x, y, z), config.state, 3);
                    }
                }
            }
        }

        // `origin.offset(-1 + random.nextInt(2), -random.nextInt(2),
        // -1 + random.nextInt(2))` (`BlockBlobFeature`).
        origin = origin.offset(
            -1 + ctx.random.next_int_bound(2),
            -ctx.random.next_int_bound(2),
            -1 + ctx.random.next_int_bound(2),
        );
    }

    true
}

// ---------------------------------------------------------------------------
// `minecraft:glowstone_blob`
// ---------------------------------------------------------------------------

/// `GlowstoneFeature.place` (`GlowstoneFeature`).
pub fn place_glowstone_blob(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `level.isEmptyBlock(origin)` (`GlowstoneFeature`).
    if !ctx.get_block_state(origin).is_air() {
        return false;
    }

    let above_state = ctx.get_block_state(origin.above(1));
    if !is_block(above_state, "minecraft:netherrack")
        && !is_block(above_state, "minecraft:basalt")
        && !is_block(above_state, "minecraft:blackstone")
    {
        return false;
    }

    let glowstone = blocks::block("minecraft:glowstone");
    // `level.setBlock(origin, Blocks.GLOWSTONE.defaultBlockState(), 2)`
    // (`GlowstoneFeature`).
    ctx.level.set_block(origin, glowstone, 2);

    for _ in 0..1500 {
        // `origin.offset(random.nextInt(8) - random.nextInt(8),
        // -random.nextInt(12), random.nextInt(8) - random.nextInt(8))`
        // (`GlowstoneFeature`) — arguments evaluate left to right.
        let place_pos = origin.offset(
            ctx.random.next_int_bound(8) - ctx.random.next_int_bound(8),
            -ctx.random.next_int_bound(12),
            ctx.random.next_int_bound(8) - ctx.random.next_int_bound(8),
        );
        if ctx.get_block_state(place_pos).is_air() {
            let mut neighbours = 0;

            // `for (Direction direction : Direction.values())`
            // (`GlowstoneFeature`).
            for direction in Direction::VALUES {
                if is_block(
                    ctx.get_block_state(place_pos.relative(direction)),
                    "minecraft:glowstone",
                ) {
                    neighbours += 1;
                }

                if neighbours > 1 {
                    break;
                }
            }

            if neighbours == 1 {
                // `level.setBlock(placePos, ..., 2)`
                // (`GlowstoneFeature`).
                ctx.level.set_block(place_pos, glowstone, 2);
            }
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `minecraft:blue_ice`
// ---------------------------------------------------------------------------

/// `BlueIceFeature.place` (`BlueIceFeature`).
pub fn place_blue_ice(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `level.getSeaLevel()` (`BlueIceFeature`) via
    // `WorldGenRegion.getSeaLevel` (`WorldGenRegion`).
    if origin.y > ctx.worldgen.sea_level - 1 {
        return false;
    }

    let is_water = |state: BlockState| is_block(state, "minecraft:water");
    if !is_water(ctx.get_block_state(origin)) && !is_water(ctx.get_block_state(origin.below(1))) {
        return false;
    }

    let mut found_packed_ice = false;

    // `for (Direction direction : Direction.values())` with the `DOWN` skip
    // (`BlueIceFeature`).
    for direction in Direction::VALUES {
        if direction != Direction::Down
            && is_block(
                ctx.get_block_state(origin.relative(direction)),
                "minecraft:packed_ice",
            )
        {
            found_packed_ice = true;
            break;
        }
    }

    if !found_packed_ice {
        return false;
    }

    let blue_ice = blocks::block("minecraft:blue_ice");
    // `level.setBlock(origin, Blocks.BLUE_ICE.defaultBlockState(), 2)`
    // (`BlueIceFeature`).
    ctx.level.set_block(origin, blue_ice, 2);

    for _ in 0..200 {
        // `int yOff = random.nextInt(5) - random.nextInt(6)`
        // (`BlueIceFeature`).
        let y_off = ctx.random.next_int_bound(5) - ctx.random.next_int_bound(6);
        let mut xz_diff = 3;
        if y_off < 2 {
            // Java integer division (`BlueIceFeature`).
            xz_diff += y_off / 2;
        }

        if xz_diff >= 1 {
            // `origin.offset(random.nextInt(xzDiff) - random.nextInt(xzDiff),
            // yOff, random.nextInt(xzDiff) - random.nextInt(xzDiff))`
            // (`BlueIceFeature`) — arguments evaluate left to right.
            let place_pos = origin.offset(
                ctx.random.next_int_bound(xz_diff) - ctx.random.next_int_bound(xz_diff),
                y_off,
                ctx.random.next_int_bound(xz_diff) - ctx.random.next_int_bound(xz_diff),
            );
            let place_state = ctx.get_block_state(place_pos);
            if place_state.is_air()
                || is_block(place_state, "minecraft:water")
                || is_block(place_state, "minecraft:packed_ice")
                || is_block(place_state, "minecraft:ice")
            {
                for direction in Direction::VALUES {
                    if is_block(
                        ctx.get_block_state(place_pos.relative(direction)),
                        "minecraft:blue_ice",
                    ) {
                        // `level.setBlock(placePos, ..., 2)`
                        // (`BlueIceFeature`).
                        ctx.level.set_block(place_pos, blue_ice, 2);
                        break;
                    }
                }
            }
        }
    }

    true
}
