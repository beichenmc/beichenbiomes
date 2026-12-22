//! `feature/rootplacers/**` ports (`RootPlacer`, `MangroveRootPlacer`).
//!
//! Vanilla threads a `BiConsumer<BlockPos, BlockState>` ("rootSetter") that
//! records the position and writes the block; the port returns the recorded
//! positions instead (the write is identical: `level.setBlock(pos, state, 19)`
//! via `TreeFeature`'s flags).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{set_prop, BlockSet};
use crate::feature::config::PlacedRef;
use crate::feature::predicates::BlockPredicate;
use crate::feature::FeaturePlaceContext;
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::tree::{valid_tree_pos, ROOT_FLAGS};
use crate::feature::{Direction, FeatureLevel, PosExt, Rng};

/// `RootPlacer.AboveRootPlacement` (`RootPlacer`).
#[derive(Clone, Debug)]
pub struct AboveRootPlacement {
    pub above_root_provider: BlockStateProvider,
    pub above_root_placement_chance: f32,
}

impl AboveRootPlacement {
    fn parse(v: &Value) -> Self {
        Self {
            above_root_provider: BlockStateProvider::parse(&v["above_root_provider"]),
            above_root_placement_chance: v["above_root_placement_chance"].as_f64().unwrap() as f32,
        }
    }
}

/// `MangroveRootPlacement` (`MangroveRootPlacement`).
#[derive(Clone, Debug)]
pub struct MangroveRootPlacement {
    pub can_grow_through: BlockSet,
    pub muddy_roots_in: BlockSet,
    pub muddy_roots_provider: BlockStateProvider,
    pub max_root_width: i32,
    pub max_root_length: i32,
    pub random_skew_chance: f32,
}

impl MangroveRootPlacement {
    fn parse(v: &Value) -> Self {
        Self {
            can_grow_through: BlockSet::parse(&v["can_grow_through"]),
            muddy_roots_in: BlockSet::parse(&v["muddy_roots_in"]),
            muddy_roots_provider: BlockStateProvider::parse(&v["muddy_roots_provider"]),
            max_root_width: v["max_root_width"].as_i64().unwrap() as i32,
            max_root_length: v["max_root_length"].as_i64().unwrap() as i32,
            random_skew_chance: v["random_skew_chance"].as_f64().unwrap() as f32,
        }
    }
}

/// `RootPlacerType` (`RootPlacerType`).
#[derive(Clone, Debug)]
pub enum RootPlacer {
    /// `MangroveRootPlacer` (`MangroveRootPlacer`).
    Mangrove {
        trunk_offset_y: IntProvider,
        root_provider: BlockStateProvider,
        above_root_placement: Option<AboveRootPlacement>,
        mangrove_root_placement: MangroveRootPlacement,
    },
}

impl RootPlacer {
    /// `RootPlacer.CODEC` dispatch (`RootPlacer`).
    pub fn parse(v: &Value) -> RootPlacer {
        match v["type"].as_str().unwrap() {
            "minecraft:mangrove_root_placer" => RootPlacer::Mangrove {
                trunk_offset_y: IntProvider::parse(&v["trunk_offset_y"]),
                root_provider: BlockStateProvider::parse(&v["root_provider"]),
                above_root_placement: v
                    .get("above_root_placement")
                    .map(AboveRootPlacement::parse),
                mangrove_root_placement: MangroveRootPlacement::parse(
                    &v["mangrove_root_placement"],
                ),
            },
            other => panic!("unimplemented root_placer {other}"),
        }
    }

    /// `RootPlacer.getTrunkOrigin` (`RootPlacer`).
    pub fn get_trunk_origin(&self, origin: BlockPos, random: &mut dyn Rng) -> BlockPos {
        match self {
            RootPlacer::Mangrove { trunk_offset_y, .. } => {
                origin.above(trunk_offset_y.sample(random))
            }
        }
    }

    /// `RootPlacer.placeRoots` (`RootPlacer`); `None` = vanilla
    /// `false` (`MangroveRootPlacer.placeRoots`, `MangroveRootPlacer`).
    pub fn place_roots(
        &self,
        level: &mut dyn FeatureLevel,
        random: &mut dyn Rng,
        origin: BlockPos,
        trunk_origin: BlockPos,
    ) -> Option<Vec<BlockPos>> {
        let RootPlacer::Mangrove {
            root_provider,
            above_root_placement,
            mangrove_root_placement,
            ..
        } = self;
        let mut root_positions: Vec<BlockPos> = Vec::new();
        let mut column_pos = origin;
        while column_pos.y < trunk_origin.y {
            if !can_place_root(level, mangrove_root_placement, column_pos) {
                return None;
            }
            column_pos = column_pos.above(1);
        }
        root_positions.push(trunk_origin.below(1));
        for dir in Direction::PLANE_HORIZONTAL {
            let pos = trunk_origin.relative(dir);
            let mut positions_in_direction: Vec<BlockPos> = Vec::new();
            if !simulate_roots(
                level,
                random,
                pos,
                dir,
                trunk_origin,
                &mut positions_in_direction,
                0,
                mangrove_root_placement,
            ) {
                return None;
            }
            root_positions.extend(positions_in_direction);
            root_positions.push(trunk_origin.relative(dir));
        }
        let mut placed = Vec::with_capacity(root_positions.len());
        for root_pos in root_positions {
            if place_root(
                level,
                random,
                root_pos,
                root_provider,
                above_root_placement.as_ref(),
                mangrove_root_placement,
                &mut placed,
            ) {
                continue;
            }
        }
        Some(placed)
    }
}

/// `MangroveRootPlacer.simulateRoots` (`MangroveRootPlacer`).
#[allow(clippy::too_many_arguments)]
fn simulate_roots(
    level: &dyn FeatureLevel,
    random: &mut dyn Rng,
    root_pos: BlockPos,
    dir: Direction,
    root_origin: BlockPos,
    root_positions: &mut Vec<BlockPos>,
    layer: i32,
    placement: &MangroveRootPlacement,
) -> bool {
    let max_root_length = placement.max_root_length;
    if layer == max_root_length || root_positions.len() as i32 > max_root_length {
        return false;
    }
    for pos in potential_root_positions(root_pos, dir, random, root_origin, placement) {
        if can_place_root(level, placement, pos) {
            root_positions.push(pos);
            if !simulate_roots(
                level,
                random,
                pos,
                dir,
                root_origin,
                root_positions,
                layer + 1,
                placement,
            ) {
                return false;
            }
        }
    }
    true
}

/// `MangroveRootPlacer.potentialRootPositions` (`MangroveRootPlacer`).
fn potential_root_positions(
    pos: BlockPos,
    prev_dir: Direction,
    random: &mut dyn Rng,
    root_origin: BlockPos,
    placement: &MangroveRootPlacement,
) -> Vec<BlockPos> {
    let below = pos.below(1);
    let next_to = pos.relative(prev_dir);
    let width = (pos.x - root_origin.x).abs()
        + (pos.y - root_origin.y).abs()
        + (pos.z - root_origin.z).abs();
    let max_root_width = placement.max_root_width;
    let random_skew_chance = placement.random_skew_chance;
    if width > max_root_width - 3 && width <= max_root_width {
        if random.next_float() < random_skew_chance {
            vec![below, next_to.below(1)]
        } else {
            vec![below]
        }
    } else if width > max_root_width {
        vec![below]
    } else if random.next_float() < random_skew_chance {
        vec![below]
    } else if random.next_boolean() {
        vec![next_to]
    } else {
        vec![below]
    }
}

/// `MangroveRootPlacer.canPlaceRoot` (`MangroveRootPlacer`).
fn can_place_root(
    level: &dyn FeatureLevel,
    placement: &MangroveRootPlacement,
    pos: BlockPos,
) -> bool {
    valid_tree_pos(level, pos) || placement.can_grow_through.matches_state(level.get_block_state(pos))
}

/// `MangroveRootPlacer.placeRoot` + `RootPlacer.placeRoot`
/// (`MangroveRootPlacer`, `RootPlacer`).
fn place_root(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    pos: BlockPos,
    root_provider: &BlockStateProvider,
    above_root_placement: Option<&AboveRootPlacement>,
    placement: &MangroveRootPlacement,
    placed: &mut Vec<BlockPos>,
) -> bool {
    if placement.muddy_roots_in.matches_state(level.get_block_state(pos)) {
        let muddy_roots = placement.muddy_roots_provider.get_state(level, random, pos);
        let state = get_potentially_waterlogged_state(level, pos, muddy_roots);
        level.set_block(pos, state, ROOT_FLAGS);
        placed.push(pos);
        return true;
    }
    // `RootPlacer.placeRoot` guards with the VIRTUAL `this.canPlaceRoot`
    // (`RootPlacer`), and `MangroveRootPlacer` overrides it with
    // `validTreePos || canGrowThrough` (`MangroveRootPlacer`).
    // Using `TreeFeature.validTreePos` here refused a root over mud/roots and
    // shifted the whole mangrove root web of the desert pyramid.
    if !can_place_root(level, placement, pos) {
        return false;
    }
    let root_state = root_provider.get_state(level, random, pos);
    let state = get_potentially_waterlogged_state(level, pos, root_state);
    level.set_block(pos, state, ROOT_FLAGS);
    placed.push(pos);
    if let Some(above) = above_root_placement {
        let above_pos = pos.above(1);
        if random.next_float() < above.above_root_placement_chance
            && level.get_block_state(above_pos).is_air()
        {
            let above_state = above.above_root_provider.get_state(level, random, above_pos);
            let state = get_potentially_waterlogged_state(level, above_pos, above_state);
            level.set_block(above_pos, state, ROOT_FLAGS);
            placed.push(above_pos);
        }
    }
    true
}

/// `RootPlacer.getPotentiallyWaterloggedState` (`RootPlacer`):
/// `level.isFluidAtPosition(pos, s -> s.is(FluidTags.WATER))`.
fn get_potentially_waterlogged_state(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
) -> BlockState {
    if state.property("waterlogged").is_some() {
        let waterlogged = level.get_fluid_state(pos).is_water();
        set_prop(state, "waterlogged", if waterlogged { "true" } else { "false" })
    } else {
        state
    }
}

/// `RootSystemConfiguration` (`RootSystemConfiguration`).
#[derive(Clone, Debug)]
pub struct RootSystemConfiguration {
    pub tree_feature: PlacedRef,
    pub required_vertical_space_for_tree: i32,
    pub level_test_distance: i32,
    pub max_level_deviation: i32,
    pub root_radius: i32,
    pub root_replaceable: BlockSet,
    pub root_state_provider: BlockStateProvider,
    pub root_placement_attempts: i32,
    pub root_column_max_height: i32,
    pub hanging_root_radius: i32,
    pub hanging_roots_vertical_span: i32,
    pub hanging_root_state_provider: BlockStateProvider,
    pub hanging_root_placement_attempts: i32,
    pub allowed_vertical_water_for_tree: i32,
    pub allowed_tree_position: BlockPredicate,
}

impl RootSystemConfiguration {
    /// `RootSystemConfiguration.CODEC` (`RootSystemConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            tree_feature: PlacedRef::parse(&v["feature"]),
            required_vertical_space_for_tree: v["required_vertical_space_for_tree"].as_i64().unwrap()
                as i32,
            level_test_distance: v["level_test_distance"].as_i64().unwrap() as i32,
            max_level_deviation: v["max_level_deviation"].as_i64().unwrap() as i32,
            root_radius: v["root_radius"].as_i64().unwrap() as i32,
            root_replaceable: BlockSet::parse(&v["root_replaceable"]),
            root_state_provider: BlockStateProvider::parse(&v["root_state_provider"]),
            root_placement_attempts: v["root_placement_attempts"].as_i64().unwrap() as i32,
            root_column_max_height: v["root_column_max_height"].as_i64().unwrap() as i32,
            hanging_root_radius: v["hanging_root_radius"].as_i64().unwrap() as i32,
            hanging_roots_vertical_span: v["hanging_roots_vertical_span"].as_i64().unwrap() as i32,
            hanging_root_state_provider: BlockStateProvider::parse(&v["hanging_root_state_provider"]),
            hanging_root_placement_attempts: v["hanging_root_placement_attempts"].as_i64().unwrap()
                as i32,
            allowed_vertical_water_for_tree: v["allowed_vertical_water_for_tree"].as_i64().unwrap()
                as i32,
            allowed_tree_position: BlockPredicate::parse(&v["allowed_tree_position"]),
        }
    }
}

/// `RootSystemFeature.place` (`RootSystemFeature`).
pub fn place_root_system(ctx: &mut FeaturePlaceContext, config: &RootSystemConfiguration) -> bool {
    let origin = ctx.origin;
    if !ctx.get_block_state(origin).is_air() {
        return false;
    }
    let mut working_pos = origin;
    if place_dirt_and_tree(ctx, config, &mut working_pos, origin) {
        place_hanging_roots(ctx, config, origin);
    }
    true
}

/// `RootSystemFeature.spaceForTree` (`RootSystemFeature`).
fn space_for_tree(
    level: &dyn FeatureLevel,
    config: &RootSystemConfiguration,
    pos: BlockPos,
) -> bool {
    let mut column_up_pos = pos;
    for i in 1..=config.required_vertical_space_for_tree {
        column_up_pos = column_up_pos.above(1);
        let state = level.get_block_state(column_up_pos);
        if !is_allowed_tree_space(state, i, config.allowed_vertical_water_for_tree) {
            return false;
        }
    }
    // `cornerPos.move(Direction.from2DDataValue(i), levelTestDistance)`;
    // `from2DDataValue(i)` = `VALUES[2 + i]` — [NORTH, SOUTH, WEST, EAST].
    if config.level_test_distance > 0 {
        for i in 0..4 {
            let corner_pos =
                pos.relative_n(Direction::VALUES[2 + i], config.level_test_distance);
            let below = level.get_block_state(corner_pos.below(config.max_level_deviation));
            let above = level.get_block_state(corner_pos.above(config.max_level_deviation));
            if below.is_air() || !above.is_air() {
                return false;
            }
        }
    }
    true
}

/// `RootSystemFeature.isAllowedTreeSpace` (`RootSystemFeature`).
fn is_allowed_tree_space(
    state: mc_data::block::BlockState,
    blocks_above_origin: i32,
    allowed_vertical_water_height: i32,
) -> bool {
    if state.is_air() {
        return true;
    }
    let blocks_above_ground = blocks_above_origin + 1;
    blocks_above_ground <= allowed_vertical_water_height
        && crate::feature::blocks::fluid_state_of(state).is_water()
}

/// `RootSystemFeature.placeDirtAndTree` (`RootSystemFeature`).
fn place_dirt_and_tree(
    ctx: &mut FeaturePlaceContext,
    config: &RootSystemConfiguration,
    working_pos: &mut BlockPos,
    pos: BlockPos,
) -> bool {
    for y in 0..config.root_column_max_height {
        *working_pos = working_pos.above(1);
        // `level.getHeight(Heightmap.Types.WORLD_SURFACE, workingPos) < workingPos.getY()`
        // (`RootSystemFeature`) — no tree below the world surface.
        if ctx
            .level
            .get_height(crate::feature::HeightmapType::WorldSurface, working_pos.x, working_pos.z)
            < working_pos.y
        {
            return false;
        }
        if config.allowed_tree_position.test(ctx.level, *working_pos)
            && space_for_tree(ctx.level, config, *working_pos)
        {
            let below_pos = working_pos.below(1);
            if crate::feature::blocks::fluid_state_of(ctx.level.get_block_state(below_pos)).is_lava()
                || !ctx.get_block_state(below_pos).physics().solid
            {
                return false;
            }
            let mut tree = config.tree_feature.get(ctx.registry);
            if tree.place(ctx.level, ctx.worldgen, ctx.registry, ctx.random, *working_pos) {
                place_dirt(ctx, config, pos.y + y, pos);
                return true;
            }
            let _ = &mut tree;
        }
    }
    false
}

/// `RootSystemFeature.placeDirt` (`RootSystemFeature`).
fn place_dirt(ctx: &mut FeaturePlaceContext, config: &RootSystemConfiguration, target_height: i32, origin: BlockPos) {
    let (origin_x, origin_z) = (origin.x, origin.z);
    let mut y = origin.y;
    while y < target_height {
        place_rooted_dirt(ctx, config, origin_x, origin_z, BlockPos::new(origin_x, y, origin_z));
        y += 1;
    }
}

/// `RootSystemFeature.placeRootedDirt` (`RootSystemFeature`).
fn place_rooted_dirt(
    ctx: &mut FeaturePlaceContext,
    config: &RootSystemConfiguration,
    origin_x: i32,
    origin_z: i32,
    working: BlockPos,
) {
    let root_radius = config.root_radius;
    let mut working_pos = working;
    for _ in 0..config.root_placement_attempts {
        working_pos = working_pos.offset(
            ctx.random.next_int_bound(root_radius) - ctx.random.next_int_bound(root_radius),
            0,
            ctx.random.next_int_bound(root_radius) - ctx.random.next_int_bound(root_radius),
        );
        if config.root_replaceable.matches_state(ctx.get_block_state(working_pos)) {
            let state = config
                .root_state_provider
                .get_state(ctx.level, ctx.random, working_pos);
            ctx.level.set_block(working_pos, state, 2);
        }
        working_pos = BlockPos::new(origin_x, working.y, origin_z);
    }
}

/// `RootSystemFeature.placeRoots` (`RootSystemFeature`).
fn place_hanging_roots(ctx: &mut FeaturePlaceContext, config: &RootSystemConfiguration, pos: BlockPos) {
    let root_radius = config.hanging_root_radius;
    let vertical_span = config.hanging_roots_vertical_span;
    for _ in 0..config.hanging_root_placement_attempts {
        let working_pos = pos.offset(
            ctx.random.next_int_bound(root_radius) - ctx.random.next_int_bound(root_radius),
            ctx.random.next_int_bound(vertical_span) - ctx.random.next_int_bound(vertical_span),
            ctx.random.next_int_bound(root_radius) - ctx.random.next_int_bound(root_radius),
        );
        if ctx.get_block_state(working_pos).is_air() {
            let target_state = config
                .hanging_root_state_provider
                .get_state(ctx.level, ctx.random, working_pos);
            if crate::feature::blocks::can_survive(target_state, ctx.level, working_pos)
                && crate::feature::blocks::is_face_sturdy(
                    ctx.get_block_state(working_pos.above(1)),
                    crate::feature::Direction::Down,
                )
            {
                ctx.level.set_block(working_pos, target_state, 2);
            }
        }
    }
}
