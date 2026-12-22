//! `feature/DeltaFeature`, `feature/BasaltColumnsFeature`,
//! `feature/BasaltPillarFeature`, `feature/ReplaceBlobsFeature` and
//! `feature/FallenTreeFeature`, plus their configuration records
//! (`configurations/{DeltaFeatureConfiguration,ColumnFeatureConfiguration,
//! ReplaceSphereConfiguration,FallenTreeConfiguration} Java`).
//!
//! Registry ids: `minecraft:delta_feature`, `minecraft:basalt_columns`,
//! `minecraft:basalt_pillar`, `minecraft:netherrack_replace_blobs`
//! (`ReplaceBlobsFeature`), `minecraft:fallen_tree`.
//!
//! `CaveSurface` (`levelgen/placement/CaveSurface`) is *not* referenced by
//! any of these five features in this version — it is only used by
//! `VegetationPatchConfiguration`/`SurfaceRules`, so it is not ported here.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{self, is_block, state_from_json};
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::tree::{sorted_by_y, valid_tree_pos, TreeDecorator, TreeDecoratorContext};
use crate::feature::{Axis, Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng};

// ---------------------------------------------------------------------------
// `BlockPos` traversal helpers (order-observable, so ported exactly)
// ---------------------------------------------------------------------------

/// `Vec3i.distManhattan` (`Vec3i`).
#[inline]
fn dist_manhattan(a: BlockPos, b: BlockPos) -> i32 {
    a.x.wrapping_sub(b.x).wrapping_abs()
        .wrapping_add(a.y.wrapping_sub(b.y).wrapping_abs())
        .wrapping_add(a.z.wrapping_sub(b.z).wrapping_abs())
}

/// `BlockPos.relative_n(Direction, int)` (`BlockPos`).
#[inline]
fn relative_steps(pos: BlockPos, dir: Direction, steps: i32) -> BlockPos {
    if steps == 0 {
        return pos;
    }
    let (dx, dy, dz) = dir.step();
    pos.offset(
        dx.wrapping_mul(steps),
        dy.wrapping_mul(steps),
        dz.wrapping_mul(steps),
    )
}

/// `BlockPos.betweenClosed` (`BlockPos`).
///
/// The vanilla cursor advances `x` fastest, then `y`, then `z`:
/// `x = index % width`, `y = (index / width) % height`,
/// `z = index / (width * height)` (`BlockPos`).
fn between_closed(
    min_x: i32,
    min_y: i32,
    min_z: i32,
    max_x: i32,
    max_y: i32,
    max_z: i32,
) -> impl Iterator<Item = BlockPos> {
    let width = max_x.wrapping_sub(min_x).wrapping_add(1);
    let height = max_y.wrapping_sub(min_y).wrapping_add(1);
    let depth = max_z.wrapping_sub(min_z).wrapping_add(1);
    let end = width.wrapping_mul(height).wrapping_mul(depth);
    (0..end).map(move |index| {
        let x = index % width;
        let slice = index / width;
        let y = slice % height;
        let z = slice / height;
        BlockPos::new(
            min_x.wrapping_add(x),
            min_y.wrapping_add(y),
            min_z.wrapping_add(z),
        )
    })
}

/// `BlockPos.withinManhattan` (`BlockPos`).
///
/// Vanilla walks Manhattan shells by ascending depth; within a shell `x` runs
/// `-maxX..=maxX`, and for every `(x, y)` the positive `z` is emitted first,
/// the mirrored `-z` on the following `next()` (the `zMirror` flag,
/// `BlockPos`). `DeltaFeature`/`ReplaceBlobsFeature` `break` out
/// of the iterator, so the order is observable.
struct WithinManhattan {
    origin_x: i32,
    origin_y: i32,
    origin_z: i32,
    reach_x: i32,
    reach_y: i32,
    reach_z: i32,
    max_depth: i32,
    current_depth: i32,
    max_x: i32,
    max_y: i32,
    x: i32,
    y: i32,
    /// `BlockPos.MutableBlockPos cursor` (`BlockPos`): the position
    /// the last `next` handed out.  The mirror step flips *its* z, so it must
    /// keep the yielded `x`/`y` — not the loop's already-incremented `y`
    /// (`this.y++` runs in the `for` update, `BlockPos`).
    cursor_x: i32,
    cursor_y: i32,
    cursor_z: i32,
    z_mirror: bool,
    done: bool,
}

fn within_manhattan(origin: BlockPos, reach_x: i32, reach_y: i32, reach_z: i32) -> WithinManhattan {
    WithinManhattan {
        origin_x: origin.x,
        origin_y: origin.y,
        origin_z: origin.z,
        reach_x,
        reach_y,
        reach_z,
        max_depth: reach_x.wrapping_add(reach_y).wrapping_add(reach_z),
        current_depth: 0,
        max_x: 0,
        max_y: 0,
        x: 0,
        y: 0,
        cursor_x: 0,
        cursor_y: 0,
        cursor_z: 0,
        z_mirror: false,
        done: false,
    }
}

impl Iterator for WithinManhattan {
    type Item = BlockPos;

    fn next(&mut self) -> Option<BlockPos> {
        if self.done {
            return None;
        }
        // `if (this.zMirror) { this.zMirror = false;
        //  this.cursor.setZ(originZ - (this.cursor.getZ() - originZ)); return cursor; }`
        // (`BlockPos`).
        if self.z_mirror {
            self.z_mirror = false;
            // `this.cursor.setZ(originZ - (this.cursor.getZ() - originZ))`
            // (`BlockPos`) — the *cursor's* z, with the cursor's
            // own x/y, i.e. the position of the previous yield.
            self.cursor_z = self.origin_z.wrapping_mul(2).wrapping_sub(self.cursor_z);
            return Some(BlockPos::new(self.cursor_x, self.cursor_y, self.cursor_z));
        }
        loop {
            // `if (this.y > this.maxY) { this.x++; if (this.x > this.maxX) { … } }`
            // (`BlockPos`).
            if self.y > self.max_y {
                self.x = self.x.wrapping_add(1);
                if self.x > self.max_x {
                    self.current_depth = self.current_depth.wrapping_add(1);
                    if self.current_depth > self.max_depth {
                        self.done = true;
                        return None;
                    }
                    self.max_x = self.reach_x.min(self.current_depth);
                    self.x = -self.max_x;
                }
                self.max_y = self
                    .reach_y
                    .min(self.current_depth.wrapping_sub(self.x.wrapping_abs()));
                self.y = -self.max_y;
            }
            let xx = self.x;
            let yy = self.y;
            let zz = self
                .current_depth
                .wrapping_sub(xx.wrapping_abs())
                .wrapping_sub(yy.wrapping_abs());
            // The vanilla `for`-update (`this.y++`, `BlockPos`) runs
            // after every body execution — including the one that yields.
            self.y = self.y.wrapping_add(1);
            if zz <= self.reach_z {
                self.z_mirror = zz != 0;
                // `found = this.cursor.set(originX + xx, originY + yy, originZ + zz)`
                // (`BlockPos`).
                self.cursor_x = self.origin_x.wrapping_add(xx);
                self.cursor_y = self.origin_y.wrapping_add(yy);
                self.cursor_z = self.origin_z.wrapping_add(zz);
                return Some(BlockPos::new(self.cursor_x, self.cursor_y, self.cursor_z));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `minecraft:delta_feature` — `DeltaFeature`
// ---------------------------------------------------------------------------

/// `DeltaFeature.CANNOT_REPLACE` (`DeltaFeature`).
const DELTA_CANNOT_REPLACE: [&str; 7] = [
    "minecraft:bedrock",
    "minecraft:nether_bricks",
    "minecraft:nether_brick_fence",
    "minecraft:nether_brick_stairs",
    "minecraft:nether_wart",
    "minecraft:chest",
    "minecraft:spawner",
];

/// `DeltaFeatureConfiguration` (`DeltaFeatureConfiguration`,
/// codec at `DeltaFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct DeltaFeatureConfiguration {
    pub contents: BlockState,
    pub rim: BlockState,
    pub size: IntProvider,
    pub rim_size: IntProvider,
}

impl DeltaFeatureConfiguration {
    /// `DeltaFeatureConfiguration.CODEC` (`DeltaFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            contents: state_from_json(&v["contents"]),
            rim: state_from_json(&v["rim"]),
            size: IntProvider::parse(&v["size"]),
            rim_size: IntProvider::parse(&v["rim_size"]),
        }
    }
}

/// `DeltaFeature.place` (`DeltaFeature`).
pub fn place_delta_feature(
    ctx: &mut FeaturePlaceContext,
    config: &DeltaFeatureConfiguration,
) -> bool {
    let origin = ctx.origin;
    let mut any_placed = false;
    // `random.nextDouble() < 0.9` (`DeltaFeature`, `RIM_SPAWN_CHANCE`
    // at `DeltaFeature`).
    let spawn_rim = ctx.random.next_double() < 0.9;
    // `spawnRim ? config.rimSize().sample(random) : 0` (`DeltaFeature`).
    let rim_x = if spawn_rim {
        config.rim_size.sample(ctx.random)
    } else {
        0
    };
    let rim_z = if spawn_rim {
        config.rim_size.sample(ctx.random)
    } else {
        0
    };
    let has_rim = spawn_rim && rim_x != 0 && rim_z != 0;
    // `config.size().sample(random)` twice (`DeltaFeature`).
    let radius_x = config.size.sample(ctx.random);
    let radius_z = config.size.sample(ctx.random);
    let radius_limit = radius_x.max(radius_z);

    // `BlockPos.withinManhattan(origin, radiusX, 0, radiusZ)`
    // (`DeltaFeature`, `BlockPos`); the `break` below
    // relies on the ascending-depth order.
    for pos in within_manhattan(origin, radius_x, 0, radius_z) {
        // `if (pos.distManhattan(origin) > radiusLimit) break;`
        // (`DeltaFeature`).
        if dist_manhattan(pos, origin) > radius_limit {
            break;
        }
        if is_clear_delta(ctx.level, pos, config) {
            if has_rim {
                any_placed = true;
                // `this.setBlock(level, pos, config.rim())` (`DeltaFeature`).
                ctx.set_block(pos, config.rim);
            }
            // `pos.offset(rimX, 0, rimZ)` (`DeltaFeature`).
            let pos_offset = pos.offset(rim_x, 0, rim_z);
            if is_clear_delta(ctx.level, pos_offset, config) {
                any_placed = true;
                // `this.setBlock(level, posOffset, config.contents())`
                // (`DeltaFeature`).
                ctx.set_block(pos_offset, config.contents);
            }
        }
    }
    any_placed
}

/// `DeltaFeature.isClear` (`DeltaFeature`).
fn is_clear_delta(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    config: &DeltaFeatureConfiguration,
) -> bool {
    let state = level.get_block_state(pos);
    // `state.is(config.contents().getBlock())` (`DeltaFeature`).
    if state.block() == config.contents.block() {
        return false;
    }
    // `CANNOT_REPLACE.contains(state.getBlock())` (`DeltaFeature`).
    if DELTA_CANNOT_REPLACE.contains(&blocks::block_name(state)) {
        return false;
    }
    // `for (Direction d : DIRECTIONS)` (`DeltaFeature`), with
    // `DIRECTIONS = Direction.values()` (`DeltaFeature`) — the crate's
    // `Direction::VALUES` is the same enum order.
    for d in Direction::VALUES {
        let is_air = level.get_block_state(pos.relative(d)).is_air();
        if (is_air && d != Direction::Up) || (!is_air && d == Direction::Up) {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// `minecraft:basalt_columns` — `BasaltColumnsFeature`
// ---------------------------------------------------------------------------

/// `BasaltColumnsFeature.CANNOT_PLACE_ON` (`BasaltColumnsFeature`).
const BASALT_COLUMNS_CANNOT_PLACE_ON: [&str; 10] = [
    "minecraft:lava",
    "minecraft:bedrock",
    "minecraft:magma_block",
    "minecraft:soul_sand",
    "minecraft:nether_bricks",
    "minecraft:nether_brick_fence",
    "minecraft:nether_brick_stairs",
    "minecraft:nether_wart",
    "minecraft:chest",
    "minecraft:spawner",
];

/// `ColumnFeatureConfiguration` (`ColumnFeatureConfiguration`,
/// codec at `ColumnFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct ColumnFeatureConfiguration {
    pub reach: IntProvider,
    pub height: IntProvider,
}

impl ColumnFeatureConfiguration {
    /// `ColumnFeatureConfiguration.CODEC` (`ColumnFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            reach: IntProvider::parse(&v["reach"]),
            height: IntProvider::parse(&v["height"]),
        }
    }
}

/// `BasaltColumnsFeature.place` (`BasaltColumnsFeature`).
pub fn place_basalt_columns(
    ctx: &mut FeaturePlaceContext,
    config: &ColumnFeatureConfiguration,
) -> bool {
    // `context.chunkGenerator().getSeaLevel()` (`BasaltColumnsFeature`).
    let lava_sea_level = ctx.worldgen.sea_level;
    let origin = ctx.origin;
    // `canPlaceAt(level, lavaSeaLevel, origin.mutable())`
    // (`BasaltColumnsFeature`).
    if !can_place_at(ctx.level, lava_sea_level, origin) {
        return false;
    }

    // `config.height().sample(random)` (`BasaltColumnsFeature`).
    let column_height = config.height.sample(ctx.random);
    // `random.nextFloat() < 0.9F` (`BasaltColumnsFeature`).
    let generate_clustered = ctx.random.next_float() < 0.9;
    let reach = column_height.min(if generate_clustered { 5 } else { 8 });
    let count = if generate_clustered { 50 } else { 15 };
    let mut placed = false;

    // `BlockPos.randomBetweenClosed(random, count, x-reach, y, z-reach,
    //  x+reach, y, z+reach)` (`BasaltColumnsFeature`,
    // `BlockPos`): every iteration draws `nextInt(width)`,
    // `nextInt(height)`, `nextInt(depth)` in that order (`BlockPos`).
    for _ in 0..count {
        let pos = BlockPos::new(
            origin.x - reach + ctx.random.next_int_bound(2 * reach + 1),
            origin.y + ctx.random.next_int_bound(1),
            origin.z - reach + ctx.random.next_int_bound(2 * reach + 1),
        );
        // `int blocksToPlaceY = columnHeight - pos.distManhattan(origin);`
        // (`BasaltColumnsFeature`).
        let blocks_to_place_y = column_height - dist_manhattan(pos, origin);
        if blocks_to_place_y >= 0 {
            // `config.reach().sample(random)` (`BasaltColumnsFeature`).
            let column_reach = config.reach.sample(ctx.random);
            placed |= place_column(
                ctx,
                lava_sea_level,
                pos,
                blocks_to_place_y,
                column_reach,
            );
        }
    }

    placed
}

/// `BasaltColumnsFeature.placeColumn` (`BasaltColumnsFeature`).
fn place_column(
    ctx: &mut FeaturePlaceContext,
    lava_sea_level: i32,
    column_origin: BlockPos,
    column_height: i32,
    reach: i32,
) -> bool {
    let mut placed_any = false;

    // `BlockPos.betweenClosed(x-reach, y, z-reach, x+reach, y, z+reach)`
    // (`BasaltColumnsFeature`) — a flat plane; the `y` component is
    // both bounds, so the betweenClosed order degenerates to x-inner/z-outer.
    for pos in between_closed(
        column_origin.x - reach,
        column_origin.y,
        column_origin.z - reach,
        column_origin.x + reach,
        column_origin.y,
        column_origin.z + reach,
    ) {
        // `int stepLimit = pos.distManhattan(origin);` (`BasaltColumnsFeature`).
        let step_limit = dist_manhattan(pos, column_origin);
        // `isAirOrLavaOcean(…) ? findSurface(…) : findAir(…)`
        // (`BasaltColumnsFeature`).
        let column_pos = if is_air_or_lava_ocean(ctx.level, lava_sea_level, pos) {
            find_surface(ctx.level, lava_sea_level, pos, step_limit)
        } else {
            find_air(ctx.level, pos, step_limit)
        };
        if let Some(column_pos) = column_pos {
            // `int blocksY = columnHeight - stepLimit / 2;`
            // (`BasaltColumnsFeature`).
            let mut blocks_y = column_height - step_limit / 2;
            let mut cursor = column_pos;
            while blocks_y >= 0 {
                if is_air_or_lava_ocean(ctx.level, lava_sea_level, cursor) {
                    // `this.setBlock(level, cursor, Blocks.BASALT.defaultBlockState())`
                    // (`BasaltColumnsFeature`).
                    ctx.set_block(cursor, blocks::block("minecraft:basalt"));
                    cursor = cursor.above(1);
                    placed_any = true;
                } else {
                    // `if (!level.getBlockState(cursor).is(Blocks.BASALT)) break;`
                    // (`BasaltColumnsFeature`).
                    if !is_block(ctx.level.get_block_state(cursor), "minecraft:basalt") {
                        break;
                    }
                    cursor = cursor.above(1);
                }
                blocks_y -= 1;
            }
        }
    }

    placed_any
}

/// `BasaltColumnsFeature.findSurface` (`BasaltColumnsFeature`).
fn find_surface(
    level: &dyn FeatureLevel,
    lava_sea_level: i32,
    mut cursor: BlockPos,
    mut limit: i32,
) -> Option<BlockPos> {
    while cursor.y > level.min_y() + 1 && limit > 0 {
        limit -= 1;
        if can_place_at(level, lava_sea_level, cursor) {
            return Some(cursor);
        }
        cursor = cursor.below(1);
    }
    None
}

/// `BasaltColumnsFeature.canPlaceAt` (`BasaltColumnsFeature`).
fn can_place_at(level: &dyn FeatureLevel, lava_sea_level: i32, cursor: BlockPos) -> bool {
    if !is_air_or_lava_ocean(level, lava_sea_level, cursor) {
        return false;
    }
    // `level.getBlockState(cursor.move(DOWN))` + `cursor.move(UP)` — the net
    // cursor movement is zero (`BasaltColumnsFeature`).
    let block_state = level.get_block_state(cursor.below(1));
    !block_state.is_air()
        && !BASALT_COLUMNS_CANNOT_PLACE_ON.contains(&blocks::block_name(block_state))
}

/// `BasaltColumnsFeature.findAir` (`BasaltColumnsFeature`).
fn find_air(level: &dyn FeatureLevel, mut cursor: BlockPos, mut limit: i32) -> Option<BlockPos> {
    // `cursor.getY() <= level.getMaxY()` (`BasaltColumnsFeature`);
    // `getMaxY()` is `getMinY() + getHeight() - 1` (`LevelHeightAccessor`).
    let max_y = level.min_y() + level.height() - 1;
    while cursor.y <= max_y && limit > 0 {
        limit -= 1;
        let block_state = level.get_block_state(cursor);
        if BASALT_COLUMNS_CANNOT_PLACE_ON.contains(&blocks::block_name(block_state)) {
            return None;
        }
        if block_state.is_air() {
            return Some(cursor);
        }
        cursor = cursor.above(1);
    }
    None
}

/// `BasaltColumnsFeature.isAirOrLavaOcean` (`BasaltColumnsFeature`).
fn is_air_or_lava_ocean(level: &dyn FeatureLevel, lava_sea_level: i32, pos: BlockPos) -> bool {
    let block_state = level.get_block_state(pos);
    block_state.is_air() || (is_block(block_state, "minecraft:lava") && pos.y <= lava_sea_level)
}

// ---------------------------------------------------------------------------
// `minecraft:basalt_pillar` — `BasaltPillarFeature`
// ---------------------------------------------------------------------------

/// `BasaltPillarFeature.place` (`BasaltPillarFeature`).
pub fn place_basalt_pillar(ctx: &mut FeaturePlaceContext) -> bool {
    let origin = ctx.origin;
    // `if (level.isEmptyBlock(origin) && !level.isEmptyBlock(origin.above(1)))`
    // (`BasaltPillarFeature`).
    if ctx.get_block_state(origin).is_air() && !ctx.get_block_state(origin.above(1)).is_air() {
        let mut pos = origin;
        let mut place_north_hangoff = true;
        let mut place_south_hangoff = true;
        let mut place_west_hangoff = true;
        let mut place_east_hangoff = true;

        // `while (level.isEmptyBlock(pos))` (`BasaltPillarFeature`).
        while ctx.get_block_state(pos).is_air() {
            // `if (level.isOutsideBuildHeight(pos)) return true;`
            // (`BasaltPillarFeature`).
            if ctx.is_outside_build_height(pos.y) {
                return true;
            }
            // `level.setBlock(pos, Blocks.BASALT.defaultBlockState(), 2)`
            // (`BasaltPillarFeature`).
            ctx.level.set_block(pos, blocks::block("minecraft:basalt"), 2);
            // The `&&` short-circuits (`BasaltPillarFeature`): once a
            // side's hang-off failed, vanilla stops consuming RNG for it.
            place_north_hangoff = place_north_hangoff && place_hang_off(ctx, pos.north(1));
            place_south_hangoff = place_south_hangoff && place_hang_off(ctx, pos.south(1));
            place_west_hangoff = place_west_hangoff && place_hang_off(ctx, pos.west(1));
            place_east_hangoff = place_east_hangoff && place_hang_off(ctx, pos.east(1));
            pos = pos.below(1);
        }

        // `pos.move(UP)` then the four base hang-offs
        // (`BasaltPillarFeature`).
        pos = pos.above(1);
        place_base_hang_off(ctx, pos.north(1));
        place_base_hang_off(ctx, pos.south(1));
        place_base_hang_off(ctx, pos.west(1));
        place_base_hang_off(ctx, pos.east(1));
        // `pos.move(DOWN)` (`BasaltPillarFeature`).
        pos = pos.below(1);

        // `for (int dx = -3; dx < 4; dx++) for (int dz = -3; dz < 4; dz++)`
        // (`BasaltPillarFeature`).
        for dx in -3..4 {
            for dz in -3..4 {
                // `int probability = Mth.abs(dx) * Mth.abs(dz);`
                // (`BasaltPillarFeature`).
                let probability = (dx as i32).wrapping_abs().wrapping_mul((dz as i32).wrapping_abs());
                // `if (random.nextInt(10) < 10 - probability)`
                // (`BasaltPillarFeature`) — drawn for every cell.
                if ctx.random.next_int_bound(10) < 10 - probability {
                    // `basePos.set(pos.offset(dx, 0, dz))` (`BasaltPillarFeature`).
                    let mut base_pos = pos.offset(dx, 0, dz);
                    let mut max_drop = 3;
                    // `while (level.isEmptyBlock(tmpPos.setWithOffset(basePos, DOWN)))`
                    // (`BasaltPillarFeature`).
                    while ctx.get_block_state(base_pos.below(1)).is_air() {
                        base_pos = base_pos.below(1);
                        max_drop -= 1;
                        if max_drop <= 0 {
                            break;
                        }
                    }
                    // `if (!level.isEmptyBlock(tmpPos.setWithOffset(basePos, DOWN)))`
                    // (`BasaltPillarFeature`).
                    if !ctx.get_block_state(base_pos.below(1)).is_air() {
                        ctx.level.set_block(base_pos, blocks::block("minecraft:basalt"), 2);
                    }
                }
            }
        }

        true
    } else {
        false
    }
}

/// `BasaltPillarFeature.placeBaseHangOff` (`BasaltPillarFeature`).
fn place_base_hang_off(ctx: &mut FeaturePlaceContext, pos: BlockPos) {
    // `if (random.nextBoolean())` (`BasaltPillarFeature`).
    if ctx.random.next_boolean() {
        ctx.level.set_block(pos, blocks::block("minecraft:basalt"), 2);
    }
}

/// `BasaltPillarFeature.placeHangOff` (`BasaltPillarFeature`).
fn place_hang_off(ctx: &mut FeaturePlaceContext, pos: BlockPos) -> bool {
    // `if (random.nextInt(10) != 0)` (`BasaltPillarFeature`).
    if ctx.random.next_int_bound(10) != 0 {
        ctx.level.set_block(pos, blocks::block("minecraft:basalt"), 2);
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// `minecraft:netherrack_replace_blobs` — `ReplaceBlobsFeature`
// ---------------------------------------------------------------------------

/// `ReplaceSphereConfiguration` (`ReplaceSphereConfiguration`,
/// codec at `ReplaceSphereConfiguration`).
#[derive(Clone, Debug)]
pub struct ReplaceSphereConfiguration {
    pub target: BlockState,
    pub state: BlockState,
    pub radius: IntProvider,
}

impl ReplaceSphereConfiguration {
    /// `ReplaceSphereConfiguration.CODEC` (`ReplaceSphereConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            target: state_from_json(&v["target"]),
            state: state_from_json(&v["state"]),
            radius: IntProvider::parse(&v["radius"]),
        }
    }
}

/// `ReplaceBlobsFeature.place` (`ReplaceBlobsFeature`).
pub fn place_netherrack_replace_blobs(
    ctx: &mut FeaturePlaceContext,
    config: &ReplaceSphereConfiguration,
) -> bool {
    let target_block = config.target.block();
    // `context.origin().mutable().clamp(Direction.Axis.Y, level.getMinY() + 1,
    //  level.getMaxY())` (`ReplaceBlobsFeature`,
    // `BlockPos`, `Mth.clamp` at `Mth`).
    let cursor = {
        let min_y = ctx.level.min_y() + 1;
        let max_y = ctx.level.min_y() + ctx.level.height() - 1;
        BlockPos::new(ctx.origin.x, ctx.origin.y.max(min_y).min(max_y), ctx.origin.z)
    };
    // `findTarget(level, cursor, targetBlock)` (`ReplaceBlobsFeature`).
    let Some(center_pos) = find_target(ctx.level, cursor, target_block) else {
        return false;
    };

    // `config.radius().sample(random)` three times, X/Y/Z order
    // (`ReplaceBlobsFeature`).
    let radius_x = config.radius.sample(ctx.random);
    let radius_y = config.radius.sample(ctx.random);
    let radius_z = config.radius.sample(ctx.random);
    let maximum_radius = radius_x.max(radius_y.max(radius_z));
    let mut replaced_any = false;

    // `BlockPos.withinManhattan(centerPos, radiusX, radiusY, radiusZ)`
    // (`ReplaceBlobsFeature`); the `break` relies on the
    // ascending-depth order.
    for pos in within_manhattan(center_pos, radius_x, radius_y, radius_z) {
        if dist_manhattan(pos, center_pos) > maximum_radius {
            break;
        }
        let block_state = ctx.level.get_block_state(pos);
        // `blockState.is(targetBlock)` (`ReplaceBlobsFeature`).
        if block_state.block() == target_block {
            // `this.setBlock(level, pos, config.replaceState)`
            // (`ReplaceBlobsFeature`).
            ctx.set_block(pos, config.state);
            replaced_any = true;
        }
    }

    replaced_any
}

/// `ReplaceBlobsFeature.findTarget` (`ReplaceBlobsFeature`).
fn find_target(
    level: &dyn FeatureLevel,
    mut cursor: BlockPos,
    target: Block,
) -> Option<BlockPos> {
    // The `> getMinY() + 1` bound means a target resting at `minY + 1` is
    // never found (`ReplaceBlobsFeature`).
    while cursor.y > level.min_y() + 1 {
        if level.get_block_state(cursor).block() == target {
            return Some(cursor);
        }
        cursor = cursor.below(1);
    }
    None
}

// ---------------------------------------------------------------------------
// `minecraft:fallen_tree` — `FallenTreeFeature`
// ---------------------------------------------------------------------------

/// `FallenTreeConfiguration` (`FallenTreeConfiguration`, codec at
/// `FallenTreeConfiguration`).
#[derive(Clone, Debug)]
pub struct FallenTreeConfiguration {
    pub trunk_provider: BlockStateProvider,
    pub log_length: IntProvider,
    pub stump_decorators: Vec<TreeDecorator>,
    pub log_decorators: Vec<TreeDecorator>,
}

impl FallenTreeConfiguration {
    /// `FallenTreeConfiguration.CODEC` (`FallenTreeConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            trunk_provider: BlockStateProvider::parse(&v["trunk_provider"]),
            log_length: IntProvider::parse(&v["log_length"]),
            stump_decorators: parse_decorators(&v["stump_decorators"]),
            log_decorators: parse_decorators(&v["log_decorators"]),
        }
    }
}

/// `TreeDecorator.CODEC.listOf()` (`FallenTreeConfiguration`).
fn parse_decorators(v: &Value) -> Vec<TreeDecorator> {
    v.as_array()
        .map(|list| list.iter().map(TreeDecorator::parse).collect())
        .unwrap_or_default()
}

/// `FallenTreeFeature.place` (`FallenTreeFeature`) — always `true`.
pub fn place_fallen_tree(
    ctx: &mut FeaturePlaceContext,
    config: &FallenTreeConfiguration,
) -> bool {
    let origin = ctx.origin;
    place_fallen_tree_inner(ctx, config, origin);
    true
}

/// `FallenTreeFeature.placeFallenTree` (`FallenTreeFeature`).
fn place_fallen_tree_inner(
    ctx: &mut FeaturePlaceContext,
    config: &FallenTreeConfiguration,
    origin: BlockPos,
) {
    // `this.placeStump(config, level, random, origin.mutable())`
    // (`FallenTreeFeature`).
    place_stump(ctx, config, origin);
    // `Direction.Plane.HORIZONTAL.getRandomDirection(random)`
    // (`FallenTreeFeature`): `Plane.HORIZONTAL`'s face array is
    // `{NORTH, EAST, SOUTH, WEST}` (`Direction`), *not* the enum
    // ordinal order (`Direction`).
    const PLANE_HORIZONTAL: [Direction; 4] = [
        Direction::North,
        Direction::East,
        Direction::South,
        Direction::West,
    ];
    let direction = PLANE_HORIZONTAL[ctx.random.next_int_bound(4) as usize];
    // `config.logLength.sample(random) - 2` (`FallenTreeFeature`).
    let log_length = config.log_length.sample(ctx.random) - 2;
    // `origin.relative(direction, 2 + random.nextInt(2)).mutable()`
    // (`FallenTreeFeature`, `BlockPos`).
    let mut log_start_pos = relative_steps(origin, direction, 2 + ctx.random.next_int_bound(2));
    // `this.setGroundHeightForFallenLogStartPos(level, logStartPos)`
    // (`FallenTreeFeature`).
    set_ground_height_for_fallen_log_start_pos(ctx, &mut log_start_pos);
    // `if (this.canPlaceEntireFallenLog(…)) this.placeFallenLog(…)`
    // (`FallenTreeFeature`).
    if can_place_entire_fallen_log(ctx, log_length, &mut log_start_pos, direction) {
        place_fallen_log(ctx, config, log_length, &mut log_start_pos, direction);
    }
}

/// `FallenTreeFeature.setGroundHeightForFallenLogStartPos`
/// (`FallenTreeFeature`); `FALLEN_LOG_MAX_FALL_HEIGHT_TO_GROUND = 5`
/// (`FallenTreeFeature`) makes the probe loop run six times.
fn set_ground_height_for_fallen_log_start_pos(
    ctx: &FeaturePlaceContext,
    log_start_pos: &mut BlockPos,
) {
    // `logStartPos.move(Direction.UP, 1)` (`FallenTreeFeature`).
    *log_start_pos = log_start_pos.above(1);
    for _ in 0..6 {
        if may_place_on(ctx, *log_start_pos) {
            return;
        }
        *log_start_pos = log_start_pos.below(1);
    }
}

/// `FallenTreeFeature.placeStump` (`FallenTreeFeature`).
fn place_stump(ctx: &mut FeaturePlaceContext, config: &FallenTreeConfiguration, origin: BlockPos) {
    // `Function.identity()` as the sideways modifier (`FallenTreeFeature`).
    let stump = place_log_block(ctx, config, origin, None);
    // `this.decorateLogs(level, random, Set.of(stump), config.stumpDecorators)`
    // (`FallenTreeFeature`) — `Set.of` of one element; `sorted_by_y`
    // reproduces the set-iteration + stable Y sort of `TreeDecorator.Context`
    // (`TreeDecorator`).
    decorate_logs(
        ctx.level,
        ctx.random,
        sorted_by_y(&vec![stump]),
        &config.stump_decorators,
        ctx.worldgen,
        ctx.registry,
    );
}

/// `FallenTreeFeature.canPlaceEntireFallenLog` (`FallenTreeFeature`).
fn can_place_entire_fallen_log(
    ctx: &FeaturePlaceContext,
    log_length: i32,
    log_start_pos: &mut BlockPos,
    direction: Direction,
) -> bool {
    let mut gap_in_ground = 0;

    for _ in 0..log_length {
        // `TreeFeature.validTreePos(level, logStartPos)` (`FallenTreeFeature`,
        // `TreeFeature`) — `crate::feature::tree::valid_tree_pos`.
        if !valid_tree_pos(ctx.level, *log_start_pos) {
            return false;
        }
        // `if (!this.isOverSolidGround(level, logStartPos))` with
        // `FALLEN_LOG_MAX_GROUND_GAP = 2` (`FallenTreeFeature`).
        if !is_over_solid_ground(ctx, *log_start_pos) {
            gap_in_ground += 1;
            if gap_in_ground > 2 {
                return false;
            }
        } else {
            gap_in_ground = 0;
        }
        *log_start_pos = log_start_pos.relative(direction);
    }

    // `logStartPos.move(direction.getOpposite(), logLength)`
    // (`FallenTreeFeature`).
    *log_start_pos = relative_steps(*log_start_pos, direction.opposite(), log_length);
    true
}

/// `FallenTreeFeature.placeFallenLog` (`FallenTreeFeature`).
fn place_fallen_log(
    ctx: &mut FeaturePlaceContext,
    config: &FallenTreeConfiguration,
    log_length: i32,
    log_start_pos: &mut BlockPos,
    direction: Direction,
) {
    // `Set<BlockPos> fallenLog = new HashSet<>()` (`FallenTreeFeature`):
    // positions are collected in placement order (with `HashSet` dedup) and
    // handed to `sorted_by_y` below, which reproduces the set's iteration order.
    let mut insertion_order: Vec<BlockPos> = Vec::new();

    for _ in 0..log_length {
        // `getSidewaysStateModifier(direction)` (`FallenTreeFeature`).
        let pos = place_log_block(ctx, config, *log_start_pos, Some(direction.axis()));
        if !insertion_order.contains(&pos) {
            insertion_order.push(pos);
        }
        *log_start_pos = log_start_pos.relative(direction);
    }

    // `this.decorateLogs(level, random, fallenLog, config.logDecorators)`
    // (`FallenTreeFeature`): `fallenLog` is a `HashSet`
    // (`FallenTreeFeature`), and `TreeDecorator.Context` copies it and
    // stable-sorts by Y (`TreeDecorator`) — `sorted_by_y` takes the
    // insertion order and reproduces that (Java hash-bucket order first).
    let logs = sorted_by_y(&insertion_order);
    decorate_logs(ctx.level, ctx.random, logs, &config.log_decorators, ctx.worldgen, ctx.registry);
}

/// `FallenTreeFeature.mayPlaceOn` (`FallenTreeFeature`).
fn may_place_on(ctx: &FeaturePlaceContext, pos: BlockPos) -> bool {
    valid_tree_pos(ctx.level, pos) && is_over_solid_ground(ctx, pos)
}

/// `FallenTreeFeature.isOverSolidGround` (`FallenTreeFeature`).
fn is_over_solid_ground(ctx: &FeaturePlaceContext, pos: BlockPos) -> bool {
    blocks::is_face_sturdy(ctx.get_block_state(pos.below(1)), Direction::Up)
}

/// `FallenTreeFeature.placeLogBlock` (`FallenTreeFeature`).
///
/// `sideways_axis` is `None` for `Function.identity()` (the stump) and
/// `Some(direction.getAxis())` for the fallen log's `trySetValue`
/// (`FallenTreeFeature`); `trySetValue` leaves the state untouched
/// when the property is absent.
fn place_log_block(
    ctx: &mut FeaturePlaceContext,
    config: &FallenTreeConfiguration,
    pos: BlockPos,
    sideways_axis: Option<Axis>,
) -> BlockPos {
    let state = config.trunk_provider.get_state(ctx.level, ctx.random, pos);
    let state = match sideways_axis {
        Some(axis) => state.with_property("axis", axis.name()).unwrap_or(state),
        None => state,
    };
    // `level.setBlock(blockPos, …, 3)` (`FallenTreeFeature`).
    ctx.level.set_block(pos, state, 3);
    // `this.markAboveForPostProcessing(level, blockPos)`
    // (`FallenTreeFeature`).
    ctx.mark_above_for_post_processing(pos);
    // `return blockPos.immutable()` (`FallenTreeFeature`).
    pos
}

/// `FallenTreeFeature.decorateLogs` (`FallenTreeFeature`) with
/// `getDecorationSetter` = `level.setBlock(pos, state, 19)`
/// (`FallenTreeFeature`).
///
/// `logs` must already be in `TreeDecorator.Context` order — the callers pass
/// `crate::feature::tree::sorted_by_y` over the vanilla insertion order.
fn decorate_logs(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    logs: Vec<BlockPos>,
    decorators: &[TreeDecorator],
    worldgen: &crate::feature::WorldgenContext,
    registry: &crate::feature::registry::FeatureRegistry,
) {
    // `if (!decorators.isEmpty())` (`FallenTreeFeature`).
    if decorators.is_empty() {
        return;
    }
    // `leaves`/`roots` are `Set.of()` (`FallenTreeFeature`).
    let mut decorator_ctx = TreeDecoratorContext {
        level,
        random,
        logs,
        leaves: Vec::new(),
        roots: Vec::new(),
        decorations: Vec::new(),
        flags: 19,
        worldgen,
        registry,
    };
    // `decorators.forEach(decorator -> decorator.place(decoratorContext))`
    // (`FallenTreeFeature`).
    for decorator in decorators {
        decorator.place(&mut decorator_ctx);
    }
}

#[cfg(test)]
mod within_manhattan_tests {
    use super::*;

    /// `BlockPos.withinManhattan` (`BlockPos`) yields the
    /// positions of `reachX x reachY x reachZ` in ascending Manhattan depth,
    /// and each position with `z != 0` is followed by its `z` mirror *at the
    /// same y* (`this.zMirror` returns `cursor` with its z flipped,
    /// `BlockPos`).  The port's mirror step used to return the
    /// loop's already-incremented y, yielding every mirrored position one
    /// block too high — `DeltaFeature` then missed rim/contents writes (the
    /// first nether full-stage divergence: chunk (0,0) rng=458, three
    /// `magma_block` writes vanilla makes and the port did not).
    #[test]
    fn within_manhattan_mirrors_at_the_same_y() {
        let origin = BlockPos::new(0, 0, 0);
        let got: Vec<(i32, i32, i32)> = within_manhattan(origin, 1, 0, 1)
            .map(|p| (p.x, p.y, p.z))
            .collect();
        // Derived from the vanilla loop for `reachX=1, reachY=0, reachZ=1`.
        let want = [
            (0, 0, 0),
            (-1, 0, 0),
            (0, 0, 1),
            (0, 0, -1),
            (1, 0, 0),
            (-1, 0, 1),
            (-1, 0, -1),
            (1, 0, 1),
            (1, 0, -1),
        ];
        assert_eq!(got, want);
    }

    /// Every yielded position is inside the Manhattan reach, appears exactly
    /// once, and — the property the bug above broke — a mirrored pair shares
    /// its `x`/`y`.
    #[test]
    fn within_manhattan_covers_the_reach_once() {
        let origin = BlockPos::new(3, 10, -5);
        let positions: Vec<(i32, i32, i32)> = within_manhattan(origin, 2, 1, 2)
            .map(|p| (p.x, p.y, p.z))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for &(x, y, z) in &positions {
            assert!(
                (x - 3).abs() + (y - 10).abs() + (z + 5).abs() <= 5,
                "({x},{y},{z}) outside the reach"
            );
            assert!(seen.insert((x, y, z)), "({x},{y},{z}) yielded twice");
        }
        // A z-mirrored pair is `(x, y, z)` / `(x, y, 2*origin_z - z)` — both
        // present, same x/y (`BlockPos` flips around the origin).
        for &(x, y, z) in &positions {
            let mirrored = (x, y, 2 * -5 - z);
            assert!(
                seen.contains(&mirrored),
                "({x},{y},{z}) has no mirror at the same y"
            );
        }
    }
}
