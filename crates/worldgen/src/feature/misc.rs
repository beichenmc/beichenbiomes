//! Miscellaneous `Feature` ports:
//! `feature/IcebergFeature`, `MonsterRoomFeature`,
//! `SnowAndFreezeFeature`, `DesertWellFeature`,
//! `BonusChestFeature`, `VoidStartPlatformFeature`,
//! `FillLayerFeature`, `ReplaceBlockFeature`, `NoOpFeature`
//! plus `configurations/{BlockStateConfiguration,LayerConfiguration,
//! ReplaceBlockConfiguration} Java`.
//!
//! Block-entity payloads (spawner mob ids, chest/brushable loot tables) are
//! written onto the level's block-entity compound
//! (`FeatureLevel::block_entity_nbt_mut`); the RNG draws vanilla performs on
//! the way (`RandomizableContainer.setBlockEntityLootTable`'s `nextLong`,
//! `SpawnerBlockEntity.setEntityId`'s mob pick) are consumed even on a level
//! without a BE store, so the decoration stream stays bit-identical.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{self, block, is_face_sturdy, is_in_tag, is_solid, state_from_json};
use crate::feature::rule_test::RuleTest;
use crate::feature::{Direction, FeatureLevel, FeaturePlaceContext, HeightmapType, PosExt, Rng};

// ---------------------------------------------------------------------------
// Small shared helpers
// ---------------------------------------------------------------------------

/// `Mth.ceil(float)` (`Mth`) — `(int)Math.ceil(v)`.
#[inline]
fn ceil_f32(value: f32) -> i32 {
    libm::ceilf(value) as i32
}

/// `BlockBehaviour.BlockStateBase.isSolidRender()` (`BlockBehaviour`).
#[inline]
fn is_solid_render(state: BlockState) -> bool {
    state.physics().solid_render
}

/// `Direction.Plane.HORIZONTAL` (`Direction`) in vanilla iteration
/// order `NORTH, EAST, SOUTH, WEST` — the order every
/// `for (Direction d : Direction.Plane.HORIZONTAL)` loop below walks.
const HORIZONTAL_PLANE: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

/// `SectionPos.blockToSectionCoord` (`SectionPos`).
#[inline]
fn block_to_section_coord(coord: i32) -> i32 {
    coord >> 4
}

/// `ChunkPos.containing(BlockPos)` (`ChunkPos`).
#[inline]
fn chunk_pos_containing(pos: BlockPos) -> mc_data::math::ChunkPos {
    mc_data::math::ChunkPos::new(
        block_to_section_coord(pos.x),
        block_to_section_coord(pos.z),
    )
}

/// `ChunkPos.getMinBlockX`/`getMinBlockZ` (`ChunkPos`).
#[inline]
fn chunk_min_block(coord: i32) -> i32 {
    coord << 4
}

/// `ChunkPos.getMaxBlockX`/`getMaxBlockZ` (`ChunkPos`).
#[inline]
fn chunk_max_block(coord: i32) -> i32 {
    (coord << 4) + 15
}

/// `Util.getRandom(List, RandomSource)` (`Util`).
#[inline]
fn get_random<'a, T>(list: &'a [T], random: &mut dyn Rng) -> &'a T {
    &list[random.next_int_bound(list.len() as i32) as usize]
}

/// `Util.toShuffledList(IntStream, RandomSource)` (`Util`) —
/// `IntArrayList.wrap(stream.toArray())` then the Fisher-Yates loop.
fn to_shuffled_list(from: i32, to: i32, random: &mut dyn Rng) -> Vec<i32> {
    let mut result: Vec<i32> = (from..=to).collect();
    let mut i = result.len() as i32;
    while i > 1 {
        let swap_to = random.next_int_bound(i) as usize;
        let last = (i - 1) as usize;
        // `result.set(i - 1, result.set(swapTo, result.getInt(i - 1)))`.
        result.swap(swap_to, last);
        i -= 1;
    }
    result
}

// ---------------------------------------------------------------------------
// `BlockStateConfiguration` (`BlockStateConfiguration`)
// ---------------------------------------------------------------------------

/// `BlockStateConfiguration` (`BlockStateConfiguration`).
#[derive(Clone, Debug)]
pub struct BlockStateConfiguration {
    pub state: BlockState,
}

impl BlockStateConfiguration {
    /// `BlockStateConfiguration.CODEC` (`BlockStateConfiguration`):
    /// `BlockState.CODEC.fieldOf("state")`.
    pub fn parse(v: &Value) -> Self {
        Self {
            state: state_from_json(&v["state"]),
        }
    }
}

// ---------------------------------------------------------------------------
// `IcebergFeature` (`IcebergFeature`)
// ---------------------------------------------------------------------------

/// `IcebergFeature.place` (`IcebergFeature`).
pub fn place_iceberg(ctx: &mut FeaturePlaceContext, config: &BlockStateConfiguration) -> bool {
    // `origin = new BlockPos(origin.getX(), context.chunkGenerator().getSeaLevel(), origin.getZ())`
    // (`IcebergFeature`).
    let origin = BlockPos::new(ctx.origin.x, ctx.worldgen.sea_level, ctx.origin.z);
    let snow_on_top = ctx.random.next_double() > 0.7;
    let main_state = config.state;
    let shape_angle = ctx.random.next_double() * 2.0 * 3.141592653589793;
    let shape_ellipse_a = 11 - ctx.random.next_int_bound(5);
    let shape_ellipse_c = 3 + ctx.random.next_int_bound(3);
    let is_ellipse = ctx.random.next_double() > 0.7;
    let mut over_water_height = if is_ellipse {
        ctx.random.next_int_bound(6) + 6
    } else {
        ctx.random.next_int_bound(15) + 3
    };
    if !is_ellipse && ctx.random.next_double() > 0.9 {
        //
        over_water_height += ctx.random.next_int_bound(19) + 7;
    }

    let under_water_height = (over_water_height + ctx.random.next_int_bound(11)).min(18);
    let width = (over_water_height + ctx.random.next_int_bound(7) - ctx.random.next_int_bound(5))
        .min(11);
    let a = if is_ellipse { shape_ellipse_a } else { 11 };

    for xo in -a..a {
        //
        for zo in -a..a {
            //
            for y_off in 0..over_water_height {
                //
                // `heightDependentRadiusRound` draws from `random` and is
                // evaluated before the `xo < radius` guard (`IcebergFeature`).
                let radius = if is_ellipse {
                    height_dependent_radius_ellipse(y_off, over_water_height, width)
                } else {
                    height_dependent_radius_round(ctx.random, y_off, over_water_height, width)
                };
                if is_ellipse || xo < radius {
                    //
                    generate_iceberg_block(
                        ctx,
                        origin,
                        over_water_height,
                        xo,
                        y_off,
                        zo,
                        radius,
                        a,
                        is_ellipse,
                        shape_ellipse_c,
                        shape_angle,
                        snow_on_top,
                        main_state,
                    );
                }
            }
        }
    }

    smooth(
        ctx,
        origin,
        width,
        over_water_height,
        is_ellipse,
        shape_ellipse_a,
    );

    for xo in -a..a {
        //
        for zo in -a..a {
            //
            let mut y_off = -1;
            while y_off > -under_water_height {
                //
                let new_a = if is_ellipse {
                    // `Mth.ceil(a * (1.0F - (float)Math.pow(yOff, 2.0) / (underWaterHeight * 8.0F)))`
                    // (`IcebergFeature`).
                    ceil_f32(
                        a as f32
                            * (1.0
                                - crate::mth::pow(y_off as f64, 2.0) as f32
                                    / (under_water_height as f32 * 8.0)),
                    )
                } else {
                    a
                };
                let radius = height_dependent_radius_steep(
                    ctx.random,
                    -y_off,
                    under_water_height,
                    width,
                );
                if xo < radius {
                    //
                    generate_iceberg_block(
                        ctx,
                        origin,
                        under_water_height,
                        xo,
                        y_off,
                        zo,
                        radius,
                        new_a,
                        is_ellipse,
                        shape_ellipse_c,
                        shape_angle,
                        snow_on_top,
                        main_state,
                    );
                }
                y_off -= 1;
            }
        }
    }

    let do_cut_out = if is_ellipse {
        ctx.random.next_double() > 0.1
    } else {
        ctx.random.next_double() > 0.7
    };
    if do_cut_out {
        //
        generate_cut_out(
            ctx,
            width,
            over_water_height,
            origin,
            is_ellipse,
            shape_ellipse_a,
            shape_angle,
            shape_ellipse_c,
        );
    }

    true
}

/// `IcebergFeature.generateCutOut` (`IcebergFeature`).
#[allow(clippy::too_many_arguments)]
fn generate_cut_out(
    ctx: &mut FeaturePlaceContext,
    width: i32,
    height: i32,
    global_origin: BlockPos,
    is_ellipse: bool,
    shape_ellipse_a: i32,
    shape_angle: f64,
    shape_ellipse_c: i32,
) {
    let random_sign_x = if ctx.random.next_boolean() { -1 } else { 1 };
    let random_sign_z = if ctx.random.next_boolean() { -1 } else { 1 };
    let mut x_off = ctx.random.next_int_bound((width / 2 - 2).max(1));
    if ctx.random.next_boolean() {
        //
        x_off = width / 2 + 1 - ctx.random.next_int_bound((width - width / 2 - 1).max(1));
    }
    let mut z_off = ctx.random.next_int_bound((width / 2 - 2).max(1));
    if ctx.random.next_boolean() {
        //
        z_off = width / 2 + 1 - ctx.random.next_int_bound((width - width / 2 - 1).max(1));
    }
    if is_ellipse {
        //
        let v = ctx.random.next_int_bound((shape_ellipse_a - 5).max(1));
        x_off = v;
        z_off = v;
    }
    let local_origin = BlockPos::new(random_sign_x * x_off, 0, random_sign_z * z_off);
    let angle = if is_ellipse {
        shape_angle + 1.5707963267948966
    } else {
        ctx.random.next_double() * 2.0 * 3.141592653589793
    };

    for y_off in 0..height - 3 {
        //
        let radius = height_dependent_radius_round(ctx.random, y_off, height, width);
        carve(
            ctx,
            radius,
            y_off,
            global_origin,
            false,
            angle,
            local_origin,
            shape_ellipse_a,
            shape_ellipse_c,
        );
    }

    let mut y_off = -1;
    // `-height + random.nextInt(5)` is re-evaluated on every iteration
    // (`IcebergFeature`).
    while y_off > -height + ctx.random.next_int_bound(5) {
        let radius = height_dependent_radius_steep(ctx.random, -y_off, height, width);
        carve(
            ctx,
            radius,
            y_off,
            global_origin,
            true,
            angle,
            local_origin,
            shape_ellipse_a,
            shape_ellipse_c,
        );
        y_off -= 1;
    }
}

/// `IcebergFeature.carve` (`IcebergFeature`).
#[allow(clippy::too_many_arguments)]
fn carve(
    ctx: &mut FeaturePlaceContext,
    radius: i32,
    y_off: i32,
    global_origin: BlockPos,
    under_water: bool,
    angle: f64,
    local_origin: BlockPos,
    shape_ellipse_a: i32,
    shape_ellipse_c: i32,
) {
    let a = radius + 1 + shape_ellipse_a / 3;
    let c = (radius - 3).min(3) + shape_ellipse_c / 2 - 1;

    for xo in -a..a {
        //
        for zo in -a..a {
            //
            let signed_dist = signed_distance_ellipse(xo, zo, local_origin, a, c, angle);
            if signed_dist < 0.0 {
                //
                let pos = global_origin.offset(xo, y_off, zo);
                let state = ctx.get_block_state(pos);
                if is_iceberg_state(state) || blocks::is_block(state, "minecraft:snow_block") {
                    //
                    if under_water {
                        // `this.setBlock(level, pos, Blocks.WATER.defaultBlockState())`
                        // → `Feature.setBlock` → `level.setBlock(pos, state, 3)`
                        // (`Feature`, `IcebergFeature`).
                        ctx.set_block(pos, block("minecraft:water"));
                    } else {
                        ctx.set_block(pos, block("minecraft:air"));
                        remove_floating_snow_layer(ctx, pos);
                    }
                }
            }
        }
    }
}

/// `IcebergFeature.removeFloatingSnowLayer` (`IcebergFeature`).
fn remove_floating_snow_layer(ctx: &mut FeaturePlaceContext, pos: BlockPos) {
    if blocks::is_block(ctx.get_block_state(pos.above(1)), "minecraft:snow") {
        //
        ctx.set_block(pos.above(1), block("minecraft:air"));
    }
}

/// `IcebergFeature.generateIcebergBlock` (`IcebergFeature`).
#[allow(clippy::too_many_arguments)]
fn generate_iceberg_block(
    ctx: &mut FeaturePlaceContext,
    origin: BlockPos,
    height: i32,
    xo: i32,
    y_off: i32,
    zo: i32,
    radius: i32,
    a: i32,
    is_ellipse: bool,
    shape_ellipse_c: i32,
    shape_angle: f64,
    snow_on_top: bool,
    main_state: BlockState,
) {
    let signed_dist = if is_ellipse {
        signed_distance_ellipse(
            xo,
            zo,
            BlockPos::ZERO,
            a,
            get_ellipse_c(y_off, height, shape_ellipse_c),
            shape_angle,
        )
    } else {
        signed_distance_circle(xo, zo, BlockPos::ZERO, radius, ctx.random)
    };
    if signed_dist < 0.0 {
        //
        let pos = origin.offset(xo, y_off, zo);
        // `double compareVal = isEllipse ? -0.5 : -6 - random.nextInt(3)`
        // (`IcebergFeature`).
        let compare_val = if is_ellipse {
            -0.5
        } else {
            -6.0 - ctx.random.next_int_bound(3) as f64
        };
        // `&&` short-circuits: the `nextDouble` is only drawn when
        // `signedDist > compareVal` (`IcebergFeature`).
        if signed_dist > compare_val && ctx.random.next_double() > 0.9 {
            return;
        }
        set_iceberg_block(
            ctx,
            pos,
            height - y_off,
            height,
            is_ellipse,
            snow_on_top,
            main_state,
        );
    }
}

/// `IcebergFeature.setIcebergBlock` (`IcebergFeature`).
fn set_iceberg_block(
    ctx: &mut FeaturePlaceContext,
    pos: BlockPos,
    h_diff: i32,
    height: i32,
    is_ellipse: bool,
    snow_on_top: bool,
    main_state: BlockState,
) {
    let state = ctx.get_block_state(pos);
    if state.is_air()
        || blocks::is_block(state, "minecraft:snow_block")
        || blocks::is_block(state, "minecraft:ice")
        || blocks::is_block(state, "minecraft:water")
    {
        //
        // `boolean randomness = !isEllipse || random.nextDouble() > 0.05`
        // (`IcebergFeature`).
        let randomness = !is_ellipse || ctx.random.next_double() > 0.05;
        let divisor = if is_ellipse { 3 } else { 2 };
        // `snowOnTop && !state.is(Blocks.WATER) && hDiff <= random.nextInt(Math.max(1,
        // height / divisor)) + height * 0.6 && randomness`
        // (`IcebergFeature`) — the `&&` chain short-circuits, so the
        // `nextInt` is only drawn when the first two hold; the sum is
        // int + double, so the comparison happens in double.
        let snow_top = snow_on_top
            && !blocks::is_block(state, "minecraft:water")
            && h_diff as f64
                <= ctx.random.next_int_bound((height / divisor).max(1)) as f64
                    + height as f64 * 0.6
            && randomness;
        if snow_top {
            ctx.set_block(pos, block("minecraft:snow_block"));
        } else {
            ctx.set_block(pos, main_state);
        }
    }
}

/// `IcebergFeature.getEllipseC` (`IcebergFeature`).
fn get_ellipse_c(y_off: i32, height: i32, shape_ellipse_c: i32) -> i32 {
    let mut c = shape_ellipse_c;
    if y_off > 0 && height - y_off <= 3 {
        //
        c -= 4 - (height - y_off);
    }
    c
}

/// `IcebergFeature.signedDistanceCircle` (`IcebergFeature`).
fn signed_distance_circle(
    xo: i32,
    zo: i32,
    origin: BlockPos,
    radius: i32,
    random: &mut dyn Rng,
) -> f64 {
    let off = 10.0f32 * crate::mth::clamp_f32(random.next_float(), 0.2, 0.8) / radius as f32;
    off as f64
        + crate::mth::pow((xo - origin.x) as f64, 2.0)
        + crate::mth::pow((zo - origin.z) as f64, 2.0)
        - crate::mth::pow(radius as f64, 2.0)
}

/// `IcebergFeature.signedDistanceEllipse` (`IcebergFeature`).
fn signed_distance_ellipse(
    xo: i32,
    zo: i32,
    origin: BlockPos,
    a: i32,
    c: i32,
    angle: f64,
) -> f64 {
    crate::mth::pow(
        ((xo - origin.x) as f64 * libm::cos(angle) - (zo - origin.z) as f64 * libm::sin(angle))
            / a as f64,
        2.0,
    ) + crate::mth::pow(
        ((xo - origin.x) as f64 * libm::sin(angle) + (zo - origin.z) as f64 * libm::cos(angle))
            / c as f64,
        2.0,
    ) - 1.0
}

/// `IcebergFeature.heightDependentRadiusRound` (`IcebergFeature`).
fn height_dependent_radius_round(
    random: &mut dyn Rng,
    y_off: i32,
    height: i32,
    width: i32,
) -> i32 {
    let k = 3.5f32 - random.next_float();
    let mut scale =
        (1.0f32 - crate::mth::pow(y_off as f64, 2.0) as f32 / (height as f32 * k)) * width as f32;
    // `height > 15 + random.nextInt(5)` always draws (`IcebergFeature`).
    if height > 15 + random.next_int_bound(5) {
        let temp_y_off = if y_off < 3 + random.next_int_bound(6) {
            //
            y_off / 2
        } else {
            y_off
        };
        scale = (1.0f32 - temp_y_off as f32 / (height as f32 * k * 0.4)) * width as f32;
    }
    ceil_f32(scale / 2.0)
}

/// `IcebergFeature.heightDependentRadiusEllipse` (`IcebergFeature`).
fn height_dependent_radius_ellipse(y_off: i32, height: i32, width: i32) -> i32 {
    let k = 1.0f32;
    let scale =
        (1.0f32 - crate::mth::pow(y_off as f64, 2.0) as f32 / (height as f32 * k)) * width as f32;
    ceil_f32(scale / 2.0)
}

/// `IcebergFeature.heightDependentRadiusSteep` (`IcebergFeature`).
fn height_dependent_radius_steep(
    random: &mut dyn Rng,
    y_off: i32,
    height: i32,
    width: i32,
) -> i32 {
    let k = 1.0f32 + random.next_float() / 2.0;
    let scale = (1.0f32 - y_off as f32 / (height as f32 * k)) * width as f32;
    ceil_f32(scale / 2.0)
}

/// `IcebergFeature.isIcebergState` (`IcebergFeature`).
fn is_iceberg_state(state: BlockState) -> bool {
    blocks::is_block(state, "minecraft:packed_ice")
        || blocks::is_block(state, "minecraft:snow_block")
        || blocks::is_block(state, "minecraft:blue_ice")
}

/// `IcebergFeature.belowIsAir` (`IcebergFeature`).
fn below_is_air(ctx: &FeaturePlaceContext, pos: BlockPos) -> bool {
    ctx.get_block_state(pos.below(1)).is_air()
}

/// `IcebergFeature.smooth` (`IcebergFeature`).
fn smooth(
    ctx: &mut FeaturePlaceContext,
    origin: BlockPos,
    width: i32,
    height: i32,
    is_ellipse: bool,
    shape_ellipse_a: i32,
) {
    let a = if is_ellipse { shape_ellipse_a } else { width / 2 };

    for x in -a..=a {
        //
        for z in -a..=a {
            //
            for y_off in 0..=height {
                //
                let pos = origin.offset(x, y_off, z);
                let state = ctx.get_block_state(pos);
                if is_iceberg_state(state) || blocks::is_block(state, "minecraft:snow") {
                    //
                    if below_is_air(ctx, pos) {
                        //
                        ctx.set_block(pos, block("minecraft:air"));
                        ctx.set_block(pos.above(1), block("minecraft:air"));
                    } else if is_iceberg_state(state) {
                        //
                        let sides = [
                            //
                            ctx.get_block_state(pos.west(1)),
                            ctx.get_block_state(pos.east(1)),
                            ctx.get_block_state(pos.north(1)),
                            ctx.get_block_state(pos.south(1)),
                        ];
                        let mut counter = 0;
                        for side in sides {
                            //
                            if !is_iceberg_state(side) {
                                counter += 1;
                            }
                        }
                        if counter >= 3 {
                            //
                            ctx.set_block(pos, block("minecraft:air"));
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `MonsterRoomFeature` (`MonsterRoomFeature`)
// ---------------------------------------------------------------------------

/// `MonsterRoomFeature.MOBS` (`MonsterRoomFeature`) — the dungeon
/// spawner picks one uniform entry (`Util.getRandom` → `nextInt(4)`).
const MONSTER_ROOM_MOB_COUNT: i32 = 4;
const MONSTER_ROOM_MOBS: [&str; 4] = [
    "minecraft:skeleton",
    "minecraft:zombie",
    "minecraft:zombie",
    "minecraft:spider",
];

/// `MonsterRoomFeature.AIR` = `Blocks.CAVE_AIR.defaultBlockState()`
/// (`MonsterRoomFeature`).
fn monster_room_air() -> BlockState {
    block("minecraft:cave_air")
}

/// `MonsterRoomFeature.place` (`MonsterRoomFeature`).
pub fn place_monster_room(ctx: &mut FeaturePlaceContext) -> bool {
    // `Feature.isReplaceable(BlockTags.FEATURES_CANNOT_REPLACE)`
    // (`Feature`, `BlockTags`).
    let replaceable = |s: BlockState| !is_in_tag(s, "minecraft:features_cannot_replace");
    let origin = ctx.origin;
    let xr = ctx.random.next_int_bound(2) + 2;
    let min_x = -xr - 1;
    let max_x = xr + 1;
    let zr = ctx.random.next_int_bound(2) + 2;
    let min_z = -zr - 1;
    let max_z = zr + 1;
    let mut hole_count = 0;

    for dx in min_x..=max_x {
        //
        for dy in -1..=4 {
            //
            for dz in min_z..=max_z {
                //
                let hole_pos = origin.offset(dx, dy, dz);
                let solid = is_solid(ctx.get_block_state(hole_pos));
                if dy == -1 && !solid {
                    return false;
                }
                if dy == 4 && !solid {
                    return false;
                }
                if (dx == min_x || dx == max_x || dz == min_z || dz == max_z)
                    && dy == 0
                    && ctx.get_block_state(hole_pos).is_air()
                    && ctx.get_block_state(hole_pos.above(1)).is_air()
                {
                    hole_count += 1;
                }
            }
        }
    }

    if !(1..=5).contains(&hole_count) {
        //
        return false;
    }

    for dx in min_x..=max_x {
        //
        for dy in (-1..=3).rev() {
            //
            for dz in min_z..=max_z {
                //
                let wall_block = origin.offset(dx, dy, dz);
                let wall_state = ctx.get_block_state(wall_block);
                if dx == min_x || dy == -1 || dz == min_z || dx == max_x || dy == 4 || dz == max_z {
                    //
                    if wall_block.y >= ctx.level.min_y()
                        && !is_solid(ctx.get_block_state(wall_block.below(1)))
                    {
                        //
                        ctx.level.set_block(wall_block, monster_room_air(), 2);
                    } else if is_solid(wall_state)
                        && !blocks::is_block(wall_state, "minecraft:chest")
                    {
                        //
                        if dy == -1 && ctx.random.next_int_bound(4) != 0 {
                            //
                            ctx.safe_set_block(
                                wall_block,
                                block("minecraft:mossy_cobblestone"),
                                &replaceable,
                            );
                        } else {
                            ctx.safe_set_block(
                                wall_block,
                                block("minecraft:cobblestone"),
                                &replaceable,
                            );
                        }
                    }
                } else if !blocks::is_block(wall_state, "minecraft:chest")
                    && !blocks::is_block(wall_state, "minecraft:spawner")
                {
                    //
                    ctx.safe_set_block(wall_block, monster_room_air(), &replaceable);
                }
            }
        }
    }

    for _cc in 0..2 {
        //
        for _i in 0..3 {
            //
            let xc = origin.x + ctx.random.next_int_bound(xr * 2 + 1) - xr;
            let yc = origin.y;
            let zc = origin.z + ctx.random.next_int_bound(zr * 2 + 1) - zr;
            let chest_pos = BlockPos::new(xc, yc, zc);
            if ctx.get_block_state(chest_pos).is_air() {
                //
                let mut wall_count = 0;
                for direction in HORIZONTAL_PLANE {
                    //
                    if is_solid(ctx.get_block_state(chest_pos.relative(direction))) {
                        wall_count += 1;
                    }
                }
                if wall_count == 1 {
                    //
                    let chest_state = reorient(&*ctx.level, chest_pos, block("minecraft:chest"));
                    ctx.safe_set_block(chest_pos, chest_state, &replaceable);
                    // `RandomizableContainer.setBlockEntityLootTable(level, random,
                    // chestPos, BuiltInLootTables.SIMPLE_DUNGEON)`
                    // (`MonsterRoomFeature`):
                    // `ChestBlockEntity.setLootTable(key, random.nextLong())` — the
                    // seed draw is unconditional, the table is resolved on the
                    // first access (`ContainerEntity/RandomizableContainer
                    // .unpackLootTable`), never at generation time.
                    let loot_seed = ctx.random.next_long();
                    if let Some(tag) = ctx.level.block_entity_nbt_mut(chest_pos) {
                        tag.insert(
                            "LootTable",
                            mc_nbt::Tag::String("minecraft:chests/simple_dungeon".to_string()),
                        );
                        tag.insert("LootTableSeed", mc_nbt::Tag::Long(loot_seed));
                    }
                    break;
                }
            }
        }
    }

    ctx.safe_set_block(origin, block("minecraft:spawner"), &replaceable);
    // `level.getBlockEntity(origin) instanceof SpawnerBlockEntity` is true in
    // vanilla (same DUMMY-tag materialisation as above), so
    // `this.randomEntityId(random)` = `Util.getRandom(MOBS, random)` draws one
    // `nextInt(4)` (`MonsterRoomFeature`,
    // `Util`); `BaseSpawner.setEntityId` → `getOrCreateNextSpawnData`
    // draws nothing for a fresh spawner (empty `spawnPotentials`,
    // `WeightedList`) and stores `SpawnData: {entity: {id: <type>}}`
    // (`BaseSpawner.save`, `BaseSpawner`).
    let mob = MONSTER_ROOM_MOBS[ctx.random.next_int_bound(MONSTER_ROOM_MOB_COUNT) as usize];
    if let Some(nbt) = ctx.level.block_entity_nbt_mut(origin) {
        crate::structure::piece::write_spawner_entity_id(nbt, mob);
    }

    true
}

/// `StructurePiece.reorient` (`StructurePiece`).
fn reorient(level: &dyn FeatureLevel, block_pos: BlockPos, block_state: BlockState) -> BlockState {
    let mut solid_neighbor: Option<Direction> = None;

    for direction in HORIZONTAL_PLANE {
        //
        let relative_pos = block_pos.relative(direction);
        let state = level.get_block_state(relative_pos);
        if blocks::is_block(state, "minecraft:chest") {
            //
            return block_state;
        }
        if is_solid_render(state) {
            //
            if solid_neighbor.is_some() {
                //
                solid_neighbor = None;
                break;
            }
            solid_neighbor = Some(direction);
        }
    }

    if let Some(dir) = solid_neighbor {
        //
        return blocks::set_prop(block_state, "facing", dir.opposite().name());
    }

    // `HorizontalDirectionalBlock.FACING` (`HorizontalDirectionalBlock`);
    // `ChestBlock`'s default is `Direction.NORTH` (`ChestBlock`).
    let mut lock_dir = Direction::parse(block_state.property("facing").unwrap_or("north"));
    let mut relative_pos = block_pos.relative(lock_dir);
    if is_solid_render(level.get_block_state(relative_pos)) {
        //
        lock_dir = lock_dir.opposite();
        relative_pos = block_pos.relative(lock_dir);
    }
    if is_solid_render(level.get_block_state(relative_pos)) {
        //
        lock_dir = clockwise(lock_dir);
        relative_pos = block_pos.relative(lock_dir);
    }
    if is_solid_render(level.get_block_state(relative_pos)) {
        //
        lock_dir = lock_dir.opposite();
        relative_pos = block_pos.relative(lock_dir);
    }
    let _ = relative_pos;
    blocks::set_prop(block_state, "facing", lock_dir.name())
}

/// `Direction.getClockWise` (`Direction`), horizontal directions
/// only (the only ones `StructurePiece.reorient` can reach).
fn clockwise(dir: Direction) -> Direction {
    match dir {
        Direction::North => Direction::East,
        Direction::South => Direction::West,
        Direction::West => Direction::North,
        Direction::East => Direction::South,
        other => panic!("{other:?} has no Y-rotated clockwise facing"),
    }
}

// ---------------------------------------------------------------------------
// `SnowAndFreezeFeature` (`SnowAndFreezeFeature`)
// ---------------------------------------------------------------------------

/// `SnowAndFreezeFeature.place` (`SnowAndFreezeFeature`).
pub fn place_freeze_top_layer(ctx: &mut FeaturePlaceContext) -> bool {
    static ICE_STATE: std::sync::LazyLock<BlockState> =
        std::sync::LazyLock::new(|| block("minecraft:ice"));
    static SNOW_STATE: std::sync::LazyLock<BlockState> =
        std::sync::LazyLock::new(|| block("minecraft:snow"));

    let origin = ctx.origin;
    if ctx.level.can_skip_freeze_top_layer(
        origin,
        &ctx.worldgen.climates,
        ctx.worldgen.sea_level,
    ) {
        return true;
    }
    let ice = *ICE_STATE;
    let snow = *SNOW_STATE;
    for dx in 0..16 {
        for dz in 0..16 {
            let x = origin.x + dx;
            let z = origin.z + dz;
            let y = ctx
                .level
                .get_height(HeightmapType::MotionBlocking, x, z);
            let top_pos = BlockPos::new(x, y, z);
            let below_pos = top_pos.below(1);
            let biome = ctx.level.get_biome(top_pos);
            let (below_temp, top_temp, has_precip) =
                crate::feature::climate::column_freeze_snow_temps_with(
                    &ctx.worldgen.climates,
                    biome,
                    top_pos,
                    ctx.worldgen.sea_level,
                );
            if crate::feature::climate::should_freeze_at_temp(ctx.level, below_pos, below_temp) {
                ctx.level.set_block(below_pos, ice, 2);
            }

            if crate::feature::climate::should_snow_at_temp(
                ctx.level,
                top_pos,
                top_temp,
                has_precip,
            ) {
                ctx.level.set_block(top_pos, snow, 2);
                let below_state = ctx.get_block_state(below_pos);
                if below_state.property("snowy").is_some() {
                    ctx.level.set_block(
                        below_pos,
                        blocks::set_prop(below_state, "snowy", "true"),
                        2,
                    );
                }
            }
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `DesertWellFeature` (`DesertWellFeature`)
// ---------------------------------------------------------------------------

/// `DesertWellFeature.place` (`DesertWellFeature`).
pub fn place_desert_well(ctx: &mut FeaturePlaceContext) -> bool {
    let mut origin = ctx.origin.above(1);
    while ctx.get_block_state(origin).is_air() && origin.y > ctx.level.min_y() + 2 {
        //
        origin = origin.below(1);
    }
    // `IS_SAND = BlockStatePredicate.forBlock(Blocks.SAND)` (`DesertWellFeature`)
    // tests `input.getBlock().equals(definition.getOwner())`
    // (`BlockStatePredicate`).
    if !blocks::is_block(ctx.get_block_state(origin), "minecraft:sand") {
        //
        return false;
    }

    for ox in -2..=2 {
        //
        for oz in -2..=2 {
            //
            if ctx.get_block_state(origin.offset(ox, -1, oz)).is_air()
                && ctx.get_block_state(origin.offset(ox, -2, oz)).is_air()
            {
                //
                return false;
            }
        }
    }

    let sand = block("minecraft:sand");
    let sand_slab = block("minecraft:sandstone_slab");
    let sandstone = block("minecraft:sandstone");
    let water = block("minecraft:water");

    for oy in -2..=0 {
        //
        for ox in -2..=2 {
            //
            for oz in -2..=2 {
                //
                ctx.level.set_block(origin.offset(ox, oy, oz), sandstone, 2);
            }
        }
    }

    ctx.level.set_block(origin, water, 2);
    for direction in HORIZONTAL_PLANE {
        //
        ctx.level.set_block(origin.relative(direction), water, 2);
    }

    let sand_center = origin.below(1);
    ctx.level.set_block(sand_center, sand, 2);
    for direction in HORIZONTAL_PLANE {
        //
        ctx.level.set_block(sand_center.relative(direction), sand, 2);
    }

    for ox in -2..=2 {
        //
        for oz in -2..=2 {
            //
            if ox == -2 || ox == 2 || oz == -2 || oz == 2 {
                //
                ctx.level.set_block(origin.offset(ox, 1, oz), sandstone, 2);
            }
        }
    }

    ctx.level.set_block(origin.offset(2, 1, 0), sand_slab, 2);
    ctx.level.set_block(origin.offset(-2, 1, 0), sand_slab, 2);
    ctx.level.set_block(origin.offset(0, 1, 2), sand_slab, 2);
    ctx.level.set_block(origin.offset(0, 1, -2), sand_slab, 2);

    for ox in -1..=1 {
        //
        for oz in -1..=1 {
            //
            let state = if ox == 0 && oz == 0 {
                sandstone
            } else {
                sand_slab
            };
            ctx.level.set_block(origin.offset(ox, 4, oz), state, 2);
        }
    }

    for oy in 1..=3 {
        //
        ctx.level.set_block(origin.offset(-1, oy, -1), sandstone, 2);
        ctx.level.set_block(origin.offset(-1, oy, 1), sandstone, 2);
        ctx.level.set_block(origin.offset(1, oy, -1), sandstone, 2);
        ctx.level.set_block(origin.offset(1, oy, 1), sandstone, 2);
    }

    let water_positions = [
        origin,
        origin.east(1),
        origin.south(1),
        origin.west(1),
        origin.north(1),
    ];
    let first = *get_random(&water_positions, ctx.random);
    place_sus_sand(ctx, first.below(1));
    let second = *get_random(&water_positions, ctx.random);
    place_sus_sand(ctx, second.below(1));

    true
}

/// `DesertWellFeature.placeSusSand` (`DesertWellFeature`).
fn place_sus_sand(ctx: &mut FeaturePlaceContext, pos: BlockPos) {
    ctx.level
        .set_block(pos, block("minecraft:suspicious_sand"), 3);
    // `level.getBlockEntity(pos, BlockEntityType.BRUSHABLE_BLOCK).ifPresent(e ->
    // e.setLootTable(BuiltInLootTables.DESERT_WELL_ARCHAEOLOGY, pos.asLong()))`
    // (`DesertWellFeature`): stored on the proto chunk's brushable block
    // entity (`BrushableBlockEntity` saves `LootTable` / `LootTableSeed`).
    // The seed is `pos.asLong()` — not a random draw.
    if let Some(tag) = ctx.level.block_entity_nbt_mut(pos) {
        tag.insert(
            "LootTable",
            mc_nbt::Tag::String(DESERT_WELL_ARCHAEOLOGY.to_string()),
        );
        tag.insert(
            "LootTableSeed",
            mc_nbt::Tag::Long(crate::aquifer::block_pos_as_long(pos.x, pos.y, pos.z)),
        );
    }
}

/// `BuiltInLootTables.DESERT_WELL_ARCHAEOLOGY`.
pub(crate) const DESERT_WELL_ARCHAEOLOGY: &str = "minecraft:archaeology/desert_well";
/// `BuiltInLootTables.SPAWN_BONUS_CHEST`.
pub(crate) const SPAWN_BONUS_CHEST: &str = "minecraft:chests/spawn_bonus_chest";

// ---------------------------------------------------------------------------
// `BonusChestFeature` (`BonusChestFeature`)
// ---------------------------------------------------------------------------

/// `BaseTorchBlock.canSurvive` (`BaseTorchBlock`) →
/// `Block.canSupportCenter(level, pos.below(1), Direction.UP)`
/// (`Block`). `SupportType.CENTER` is approximated with the
/// extracted `SupportType.FULL` face-sturdiness (`sturdy_faces`) — the two
/// differ only for shapes that cover the 2×2 center column without being full
/// blocks; the bonus chest's torches sit on heightmap surface blocks.
fn torch_can_survive(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    is_face_sturdy(level.get_block_state(pos.below(1)), Direction::Up)
}

/// `BonusChestFeature.place` (`BonusChestFeature`).
pub fn place_bonus_chest(ctx: &mut FeaturePlaceContext) -> bool {
    let chunk_pos = chunk_pos_containing(ctx.origin);
    let x_poses = to_shuffled_list(
        chunk_min_block(chunk_pos.x),
        chunk_max_block(chunk_pos.x),
        ctx.random,
    );
    let z_poses = to_shuffled_list(
        chunk_min_block(chunk_pos.z),
        chunk_max_block(chunk_pos.z),
        ctx.random,
    );

    for x in x_poses {
        //
        for z in z_poses.iter().copied() {
            //
            // `level.getHeightmapPos(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES, mutPos)`
            // (`BonusChestFeature`) → `new BlockPos(x, level.getHeight(type, x, z), z)`
            // (`LevelReader`).
            let chest_pos = BlockPos::new(
                x,
                ctx.level
                    .get_height(HeightmapType::MotionBlockingNoLeaves, x, z),
                z,
            );
            let existing = ctx.get_block_state(chest_pos);
            if existing.is_air() || existing.collision_shape().is_empty() {
                //
                ctx.level.set_block(chest_pos, block("minecraft:chest"), 2);
                // `RandomizableContainer.setBlockEntityLootTable(level, random,
                // chestPos, BuiltInLootTables.SPAWN_BONUS_CHEST)`
                // (`BonusChestFeature`) — the chest block entity is
                // materialised from the proto chunk's DUMMY tag
                // (`WorldGenRegion`), so one `nextLong` is drawn and stored
                // with the table on the chest, resolved on first open.
                let loot_seed = ctx.random.next_long();
                if let Some(tag) = ctx.level.block_entity_nbt_mut(chest_pos) {
                    tag.insert(
                        "LootTable",
                        mc_nbt::Tag::String(SPAWN_BONUS_CHEST.to_string()),
                    );
                    tag.insert("LootTableSeed", mc_nbt::Tag::Long(loot_seed));
                }
                let torch = block("minecraft:torch");
                for direction in HORIZONTAL_PLANE {
                    //
                    let torch_pos = chest_pos.relative(direction);
                    if torch_can_survive(&*ctx.level, torch_pos) {
                        //
                        ctx.level.set_block(torch_pos, torch, 2);
                    }
                }
                return true;
            }
        }
    }

    false
}

// ---------------------------------------------------------------------------
// `VoidStartPlatformFeature` (`VoidStartPlatformFeature`)
// ---------------------------------------------------------------------------

/// `VoidStartPlatformFeature.PLATFORM_OFFSET` (`VoidStartPlatformFeature`).
const PLATFORM_OFFSET: BlockPos = BlockPos::new(8, 3, 8);
/// `VoidStartPlatformFeature.PLATFORM_ORIGIN_CHUNK` =
/// `ChunkPos.containing(new BlockPos(8, 3, 8))` = `(0, 0)`
/// (`VoidStartPlatformFeature`, `ChunkPos`).
const PLATFORM_ORIGIN_CHUNK: mc_data::math::ChunkPos = mc_data::math::ChunkPos::new(0, 0);
/// `VoidStartPlatformFeature.PLATFORM_RADIUS` (`VoidStartPlatformFeature`).
const PLATFORM_RADIUS: i32 = 16;
/// `VoidStartPlatformFeature.PLATFORM_RADIUS_CHUNKS` (`VoidStartPlatformFeature`).
const PLATFORM_RADIUS_CHUNKS: i32 = 1;

/// `VoidStartPlatformFeature.checkerboardDistance`
/// (`VoidStartPlatformFeature`).
fn checkerboard_distance(xa: i32, za: i32, xb: i32, zb: i32) -> i32 {
    // Java `Math.abs(int)` wraps for `i32::MIN`; `wrapping_abs` matches.
    (xa - xb).wrapping_abs().max((za - zb).wrapping_abs())
}

/// `VoidStartPlatformFeature.place` (`VoidStartPlatformFeature`).
pub fn place_void_start_platform(ctx: &mut FeaturePlaceContext) -> bool {
    let current_chunk_pos = chunk_pos_containing(ctx.origin);
    if checkerboard_distance(
        current_chunk_pos.x,
        current_chunk_pos.z,
        PLATFORM_ORIGIN_CHUNK.x,
        PLATFORM_ORIGIN_CHUNK.z,
    ) > PLATFORM_RADIUS_CHUNKS
    {
        //
        return true;
    }

    // `PLATFORM_OFFSET.atY(context.origin().getY() + PLATFORM_OFFSET.getY())`
    // (`VoidStartPlatformFeature`).
    let platform_origin = BlockPos::new(
        PLATFORM_OFFSET.x,
        ctx.origin.y + PLATFORM_OFFSET.y,
        PLATFORM_OFFSET.z,
    );

    for z in chunk_min_block(current_chunk_pos.z)..=chunk_max_block(current_chunk_pos.z) {
        //
        for x in chunk_min_block(current_chunk_pos.x)..=chunk_max_block(current_chunk_pos.x) {
            //
            if checkerboard_distance(platform_origin.x, platform_origin.z, x, z) <= PLATFORM_RADIUS
            {
                //
                let pos = BlockPos::new(x, platform_origin.y, z);
                if pos == platform_origin {
                    //
                    ctx.level
                        .set_block(pos, block("minecraft:cobblestone"), 2);
                } else {
                    ctx.level.set_block(pos, block("minecraft:stone"), 2);
                }
            }
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `LayerConfiguration` + `FillLayerFeature`
// ---------------------------------------------------------------------------

/// `LayerConfiguration` (`LayerConfiguration`).
#[derive(Clone, Debug)]
pub struct LayerConfiguration {
    pub height: i32,
    pub state: BlockState,
}

impl LayerConfiguration {
    /// `LayerConfiguration.CODEC` (`LayerConfiguration`):
    /// `intRange(0, DimensionType.Y_SIZE)` `height` + `BlockState.CODEC` `state`.
    pub fn parse(v: &Value) -> Self {
        Self {
            height: v["height"].as_i64().unwrap() as i32,
            state: state_from_json(&v["state"]),
        }
    }
}

/// `FillLayerFeature.place` (`FillLayerFeature`).
pub fn place_fill_layer(ctx: &mut FeaturePlaceContext, config: &LayerConfiguration) -> bool {
    let origin = ctx.origin;
    for dx in 0..16 {
        //
        for dz in 0..16 {
            //
            let x = origin.x + dx;
            let z = origin.z + dz;
            let y = ctx.level.min_y() + config.height;
            let pos = BlockPos::new(x, y, z);
            if ctx.get_block_state(pos).is_air() {
                //
                ctx.level.set_block(pos, config.state, 2);
            }
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `ReplaceBlockConfiguration` + `ReplaceBlockFeature`
// ---------------------------------------------------------------------------

/// `ReplaceBlockConfiguration` (`ReplaceBlockConfiguration`).
#[derive(Clone, Debug)]
pub struct ReplaceBlockConfiguration {
    pub target_states: Vec<TargetBlockState>,
}

impl ReplaceBlockConfiguration {
    /// `ReplaceBlockConfiguration.CODEC` (`ReplaceBlockConfiguration`):
    /// `Codec.list(OreConfiguration.TargetBlockState.CODEC).fieldOf("targets")`.
    pub fn parse(v: &Value) -> Self {
        Self {
            target_states: v["targets"]
                .as_array()
                .unwrap_or_else(|| panic!("replace_block needs targets: {v}"))
                .iter()
                .map(|t| TargetBlockState {
                    target: RuleTest::parse(&t["target"]),
                    state: state_from_json(&t["state"]),
                })
                .collect(),
        }
    }
}

/// `OreConfiguration.TargetBlockState` (`OreConfiguration`) — the
/// shared `feature/ore.rs` type; `replace_block` is the other user of it.
pub use crate::feature::ore::TargetBlockState;

/// `ReplaceBlockFeature.place` (`ReplaceBlockFeature`).
pub fn place_replace_single_block(
    ctx: &mut FeaturePlaceContext,
    config: &ReplaceBlockConfiguration,
) -> bool {
    let origin = ctx.origin;
    for target_state in &config.target_states {
        //
        let state = ctx.get_block_state(origin);
        // `ReplaceBlockFeature`: `replacement.target().test(level.getBlockState(origin), origin, random)`.
        if target_state.target.test_at(state, origin, ctx.random) {
            //
            ctx.level.set_block(origin, target_state.state, 2);
            break;
        }
    }

    true
}

// ---------------------------------------------------------------------------
// `NoOpFeature`
// ---------------------------------------------------------------------------

/// `NoOpFeature.place` (`NoOpFeature`).
pub fn place_no_op(_ctx: &mut FeaturePlaceContext) -> bool {
    true
}
