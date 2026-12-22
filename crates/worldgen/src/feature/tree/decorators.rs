//! `feature/treedecorators/**` ports (`TreeDecorator`,
//! `TreeDecoratorType` and every concrete decorator).
//!
//! `TreeDecorator.Context` (`TreeDecorator`) is
//! [`TreeDecoratorContext`]; the position lists arrive in Java `HashSet`
//! bucket order and are stable-sorted by Y by the caller
//! (`crate::feature::tree::sorted_by_y`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::set_prop;
use crate::feature::states::BlockStateProvider;
use crate::feature::{Direction, FeatureLevel, PosExt, Rng};

/// `TreeDecorator.Context` (`TreeDecorator`).
pub struct TreeDecoratorContext<'a> {
    pub level: &'a mut dyn FeatureLevel,
    pub random: &'a mut dyn Rng,
    /// `logs` — stable-sorted by Y (`TreeDecorator`).
    pub logs: Vec<BlockPos>,
    /// `leaves` — stable-sorted by Y.
    pub leaves: Vec<BlockPos>,
    /// `roots` — stable-sorted by Y.
    pub roots: Vec<BlockPos>,
    /// The decoration setter's recorded positions (`TreeFeature`).
    pub decorations: Vec<BlockPos>,
    /// `TreeFeature`'s write flags (19).
    pub flags: i32,
    /// Generator parameters for nested configured-feature placement
    /// (`PaleMossDecorator` places `minecraft:pale_moss_patch`).
    pub worldgen: &'a crate::feature::WorldgenContext,
    pub registry: &'a crate::feature::registry::FeatureRegistry,
}

impl TreeDecoratorContext<'_> {
    /// `Context.setBlock` (`TreeDecorator`).
    pub fn set_block(&mut self, pos: BlockPos, state: BlockState) {
        self.decorations.push(pos);
        self.level.set_block(pos, state, self.flags);
    }

    /// `Context.placeVine` (`TreeDecorator`).
    pub fn place_vine(&mut self, pos: BlockPos, direction: Direction) {
        let state = crate::feature::blocks::block("minecraft:vine");
        let state = if state.property(direction.name()).is_some() {
            set_prop(state, direction.name(), "true")
        } else {
            state
        };
        self.set_block(pos, state);
    }

    /// `Context.isAir` (`TreeDecorator`).
    pub fn is_air(&self, pos: BlockPos) -> bool {
        self.level.get_block_state(pos).is_air()
    }

    /// `Context.checkBlock` (`TreeDecorator`).
    pub fn check_block(&self, pos: BlockPos, predicate: &dyn Fn(BlockState) -> bool) -> bool {
        predicate(self.level.get_block_state(pos))
    }

    /// `Context.isReplaceable` (`TreeDecorator`).
    pub fn is_replaceable(&self, pos: BlockPos) -> bool {
        self.level.get_block_state(pos).physics().replaceable
    }

    /// `Context.isWaterOrWaterNearby` (`TreeDecorator`).
    pub fn is_water_or_water_nearby(&self, pos: BlockPos) -> bool {
        let water = |p: BlockPos| {
            crate::feature::blocks::is_block(self.level.get_block_state(p), "minecraft:water")
        };
        if water(pos) {
            return true;
        }
        // `east`, `west`, `north`, `south` in that order.
        for (dx, dz) in [(1, 0), (-1, 0), (0, -1), (0, 1)] {
            if water(pos.offset(dx, 0, dz)) {
                return true;
            }
        }
        false
    }
}

/// `TreeDecoratorType` (`TreeDecoratorType`).
#[derive(Clone, Debug)]
pub enum TreeDecorator {
    /// `TrunkVineDecorator` (`TrunkVineDecorator`).
    TrunkVine,
    /// `LeaveVineDecorator` (`LeaveVineDecorator`).
    LeaveVine { probability: f32 },
    /// `PaleMossDecorator` (`PaleMossDecorator`).
    PaleMoss {
        leaves_probability: f32,
        trunk_probability: f32,
        ground_probability: f32,
    },
    /// `CreakingHeartDecorator` (`CreakingHeartDecorator`).
    CreakingHeart { probability: f32 },
    /// `CocoaDecorator` (`CocoaDecorator`).
    Cocoa { probability: f32 },
    /// `BeehiveDecorator` (`BeehiveDecorator`).
    Beehive { probability: f32 },
    /// `AlterGroundDecorator` (`AlterGroundDecorator`).
    AlterGround { provider: BlockStateProvider },
    /// `AttachedToLeavesDecorator` (`AttachedToLeavesDecorator`).
    AttachedToLeaves {
        probability: f32,
        exclusion_radius_xz: i32,
        exclusion_radius_y: i32,
        block_provider: BlockStateProvider,
        required_empty_blocks: i32,
        directions: Vec<Direction>,
    },
    /// `PlaceOnGroundDecorator` (`PlaceOnGroundDecorator`).
    PlaceOnGround {
        tries: i32,
        radius: i32,
        height: i32,
        block_state_provider: BlockStateProvider,
    },
    /// `ShelfMushroomDecorator` (`ShelfMushroomDecorator`), new in
    /// 26.3.
    ShelfMushroom { probability: f32 },
    /// `AttachedToLogsDecorator` (`AttachedToLogsDecorator`).
    AttachedToLogs {
        probability: f32,
        block_provider: BlockStateProvider,
        directions: Vec<Direction>,
    },
}

impl TreeDecorator {
    /// `TreeDecorator.CODEC` dispatch (`TreeDecorator`).
    pub fn parse(v: &Value) -> TreeDecorator {
        let dirs = |v: &Value| {
            v["directions"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|d| Direction::parse(d.as_str().unwrap()))
                        .collect()
                })
                .unwrap_or_default()
        };
        match v["type"].as_str().unwrap() {
            "minecraft:trunk_vine" => TreeDecorator::TrunkVine,
            "minecraft:leave_vine" => TreeDecorator::LeaveVine {
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            "minecraft:pale_moss" => TreeDecorator::PaleMoss {
                leaves_probability: v["leaves_probability"].as_f64().unwrap() as f32,
                trunk_probability: v["trunk_probability"].as_f64().unwrap() as f32,
                ground_probability: v["ground_probability"].as_f64().unwrap() as f32,
            },
            "minecraft:creaking_heart" => TreeDecorator::CreakingHeart {
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            "minecraft:cocoa" => TreeDecorator::Cocoa {
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            "minecraft:beehive" => TreeDecorator::Beehive {
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            "minecraft:alter_ground" => TreeDecorator::AlterGround {
                provider: BlockStateProvider::parse(&v["provider"]),
            },
            "minecraft:attached_to_leaves" => TreeDecorator::AttachedToLeaves {
                probability: v["probability"].as_f64().unwrap() as f32,
                exclusion_radius_xz: v["exclusion_radius_xz"].as_i64().unwrap() as i32,
                exclusion_radius_y: v["exclusion_radius_y"].as_i64().unwrap() as i32,
                block_provider: BlockStateProvider::parse(&v["block_provider"]),
                required_empty_blocks: v["required_empty_blocks"].as_i64().unwrap() as i32,
                directions: dirs(v),
            },
            // `ShelfMushroomDecorator.CODEC`
            // (`ShelfMushroomDecorator`).
            "minecraft:shelf_mushroom" => TreeDecorator::ShelfMushroom {
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            "minecraft:place_on_ground" => TreeDecorator::PlaceOnGround {
                tries: v["tries"].as_i64().unwrap_or(128) as i32,
                radius: v["radius"].as_i64().unwrap_or(2) as i32,
                height: v["height"].as_i64().unwrap_or(1) as i32,
                block_state_provider: BlockStateProvider::parse(&v["block_state_provider"]),
            },
            "minecraft:attached_to_logs" => TreeDecorator::AttachedToLogs {
                probability: v["probability"].as_f64().unwrap() as f32,
                block_provider: BlockStateProvider::parse(&v["block_provider"]),
                directions: dirs(v),
            },
            other => panic!("unimplemented tree_decorator {other}"),
        }
    }

    /// `TreeDecorator.place` for every concrete decorator.
    pub fn place(&self, context: &mut TreeDecoratorContext) {
        match self {
            // `TrunkVineDecorator.place` (`TrunkVineDecorator`).
            TreeDecorator::TrunkVine => {
                let logs = context.logs.clone();
                for pos in logs {
                    if context.random.next_int_bound(3) > 0 {
                        let west = pos.west(1);
                        if context.is_air(west) {
                            context.place_vine(west, Direction::East);
                        }
                    }
                    if context.random.next_int_bound(3) > 0 {
                        let east = pos.east(1);
                        if context.is_air(east) {
                            context.place_vine(east, Direction::West);
                        }
                    }
                    if context.random.next_int_bound(3) > 0 {
                        let north = pos.north(1);
                        if context.is_air(north) {
                            context.place_vine(north, Direction::South);
                        }
                    }
                    if context.random.next_int_bound(3) > 0 {
                        let south = pos.south(1);
                        if context.is_air(south) {
                            context.place_vine(south, Direction::North);
                        }
                    }
                }
            }
            // `LeaveVineDecorator.place` (`LeaveVineDecorator`).
            TreeDecorator::LeaveVine { probability } => {
                let leaves = context.leaves.clone();
                for pos in leaves {
                    if context.random.next_float() < *probability {
                        let west = pos.west(1);
                        if context.is_air(west) {
                            add_hanging_vine(context, west, Direction::East);
                        }
                    }
                    if context.random.next_float() < *probability {
                        let east = pos.east(1);
                        if context.is_air(east) {
                            add_hanging_vine(context, east, Direction::West);
                        }
                    }
                    if context.random.next_float() < *probability {
                        let north = pos.north(1);
                        if context.is_air(north) {
                            add_hanging_vine(context, north, Direction::South);
                        }
                    }
                    if context.random.next_float() < *probability {
                        let south = pos.south(1);
                        if context.is_air(south) {
                            add_hanging_vine(context, south, Direction::North);
                        }
                    }
                }
            }
            // `CocoaDecorator.place` (`CocoaDecorator`).
            TreeDecorator::Cocoa { probability } => {
                if context.random.next_float() >= *probability {
                    return;
                }
                let logs = context.logs.clone();
                if logs.is_empty() {
                    return;
                }
                let tree_y = logs[0].y;
                for pos in logs {
                    if pos.y - tree_y > 2 {
                        continue;
                    }
                    for direction in Direction::PLANE_HORIZONTAL {
                        if context.random.next_float() <= 0.25 {
                            let opposite = direction.opposite();
                            let cocoa_pos = pos.offset(opposite.step().0, 0, opposite.step().2);
                            if context.is_air(cocoa_pos) {
                                let mut state =
                                    crate::feature::blocks::block("minecraft:cocoa");
                                state = set_prop(
                                    state,
                                    "age",
                                    &context.random.next_int_bound(3).to_string(),
                                );
                                state = set_prop(state, "facing", direction.name());
                                context.set_block(cocoa_pos, state);
                            }
                        }
                    }
                }
            }
            // `BeehiveDecorator.place` (`BeehiveDecorator`).
            TreeDecorator::Beehive { probability } => {
                place_beehive_lazy(context, *probability, &[]);
            }
            // `CreakingHeartDecorator.place` (`CreakingHeartDecorator`).
            TreeDecorator::CreakingHeart { probability } => {
                let logs = context.logs.clone();
                if logs.is_empty() || context.random.next_float() >= *probability {
                    return;
                }
                let mut heart_placements = logs.clone();
                shuffle(&mut heart_placements, context.random);
                let target_pos = heart_placements.into_iter().find(|pos| {
                    Direction::VALUES.iter().all(|dir| {
                        context.check_block(pos.relative(*dir), &|state| {
                            crate::feature::blocks::is_in_tag(state, "minecraft:logs")
                        })
                    })
                });
                if let Some(target_pos) = target_pos {
                    let mut state =
                        crate::feature::blocks::block("minecraft:creaking_heart");
                    // `CreakingHeartBlock.STATE` = `BlockStateProperties.
                    // CREAKING_HEART_STATE` (`BlockStateProperties`,
                    // values uprooted/dormant/awake) — not a `state` property.
                    state = set_prop(state, "creaking_heart_state", "dormant");
                    state = set_prop(state, "natural", "true");
                    context.set_block(target_pos, state);
                }
            }
            // `AlterGroundDecorator.place` (`AlterGroundDecorator`).
            TreeDecorator::AlterGround { provider } => {
                let block_positions = lowest_trunk_or_root(context);
                if block_positions.is_empty() {
                    return;
                }
                let min_y = block_positions[0].y;
                for pos in block_positions.clone() {
                    if pos.y != min_y {
                        continue;
                    }
                    alter_ground_circle(context, provider, pos.west(1).north(1));
                    alter_ground_circle(context, provider, pos.east(1).east(1).north(1));
                    alter_ground_circle(context, provider, pos.west(1).south(1).south(1));
                    alter_ground_circle(context, provider, pos.east(1).east(1).south(1).south(1));
                    for _ in 0..5 {
                        let placement = context.random.next_int_bound(64);
                        let xx = placement % 8;
                        let zz = placement / 8;
                        if xx == 0 || xx == 7 || zz == 0 || zz == 7 {
                            alter_ground_circle(
                                context,
                                provider,
                                pos.offset(-3 + xx, 0, -3 + zz),
                            );
                        }
                    }
                }
            }
            // `PlaceOnGroundDecorator.place` (`PlaceOnGroundDecorator`).
            TreeDecorator::PlaceOnGround {
                tries,
                radius,
                height,
                block_state_provider,
            } => {
                let block_positions = lowest_trunk_or_root(context);
                if block_positions.is_empty() {
                    return;
                }
                let min_y = block_positions[0].y;
                let mut min_x = block_positions[0].x;
                let mut max_x = block_positions[0].x;
                let mut min_z = block_positions[0].z;
                let mut max_z = block_positions[0].z;
                for position in &block_positions {
                    if position.y == min_y {
                        min_x = min_x.min(position.x);
                        max_x = max_x.max(position.x);
                        min_z = min_z.min(position.z);
                        max_z = max_z.max(position.z);
                    }
                }
                let (bb_min_x, bb_max_x) = (min_x - radius, max_x + radius);
                let (bb_min_y, bb_max_y) = (min_y - height, min_y + height);
                let (bb_min_z, bb_max_z) = (min_z - radius, max_z + radius);
                static LITTER_OUT: std::sync::LazyLock<Option<String>> =
                    std::sync::LazyLock::new(|| std::env::var("BEICHEN_LITTER_OUT").ok());
                static VINE_BLOCK: std::sync::LazyLock<mc_data::block::Block> =
                    std::sync::LazyLock::new(|| {
                        mc_data::block::Block::from_name("minecraft:vine").unwrap()
                    });
                let litter_path = LITTER_OUT.as_deref();
                let vine_block = *VINE_BLOCK;
                if let Some(path) = litter_path {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                    {
                        let _ = writeln!(
                            f,
                            "BB {} {} {} {} {} {} tries={}",
                            bb_min_x, bb_max_x, bb_min_y, bb_max_y, bb_min_z, bb_max_z, tries
                        );
                    }
                }
                for _ in 0..*tries {
                    let pos = BlockPos::new(
                        context.random.next_int_between(bb_min_x, bb_max_x),
                        context.random.next_int_between(bb_min_y, bb_max_y),
                        context.random.next_int_between(bb_min_z, bb_max_z),
                    );
                    // `PlaceOnGroundDecorator.attemptToPlaceBlockAbove`
                    // (`PlaceOnGroundDecorator`).
                    let above_pos = pos.above(1);
                    let above_state = context.level.get_block_state(above_pos);
                    let above_ok = above_state.is_air() || above_state.block() == vine_block;
                    if let Some(path) = litter_path {
                        let solid_render = pos_state_solid_render(context, pos);
                        let height_ok = context
                            .level
                            .get_height(
                                crate::feature::blocks::HeightmapType::MotionBlockingNoLeaves,
                                pos.x,
                                pos.z,
                            )
                            <= above_pos.y;
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                        {
                            let _ = writeln!(
                                f,
                                "TRY {} {} {} above={} solid={} height={} abovestate={}",
                                pos.x, pos.y, pos.z, above_ok, solid_render, height_ok, crate::feature::blocks::block_name(above_state)
                            );
                        }
                        if above_ok && solid_render && height_ok {
                            let state = block_state_provider.get_state(
                                context.level,
                                context.random,
                                above_pos,
                            );
                            context.set_block(above_pos, state);
                        }
                    } else if above_ok
                        && pos_state_solid_render(context, pos)
                        && context.level.get_height(
                            crate::feature::blocks::HeightmapType::MotionBlockingNoLeaves,
                            pos.x,
                            pos.z,
                        ) <= above_pos.y
                    {
                        let state = block_state_provider.get_state(
                            context.level,
                            context.random,
                            above_pos,
                        );
                        context.set_block(above_pos, state);
                    }
                }
            }
            // `AttachedToLeavesDecorator.place` (`AttachedToLeavesDecorator`).
            TreeDecorator::AttachedToLeaves {
                probability,
                exclusion_radius_xz,
                exclusion_radius_y,
                block_provider,
                required_empty_blocks,
                directions,
            } => {
                let mut propagule_blacklist: Vec<BlockPos> = Vec::new();
                let leaves = shuffled_copy(&context.leaves, context.random);
                for leaf_pos in leaves {
                    let direction = directions
                        [context.random.next_int_bound(directions.len() as i32) as usize];
                    let placement_pos = leaf_pos.relative(direction);
                    if propagule_blacklist.contains(&placement_pos)
                        || !(context.random.next_float() < *probability)
                    {
                        continue;
                    }
                    let mut has_empty = true;
                    for i in 1..=*required_empty_blocks {
                        if !context.is_air(relative_n(leaf_pos, direction, i)) {
                            has_empty = false;
                            break;
                        }
                    }
                    if !has_empty {
                        continue;
                    }
                    let corner1 = placement_pos.offset(
                        -exclusion_radius_xz,
                        -exclusion_radius_y,
                        -exclusion_radius_xz,
                    );
                    let corner2 = placement_pos.offset(
                        *exclusion_radius_xz,
                        *exclusion_radius_y,
                        *exclusion_radius_xz,
                    );
                    for pos in between_closed(corner1, corner2) {
                        propagule_blacklist.push(pos);
                    }
                    let state =
                        block_provider.get_state(context.level, context.random, placement_pos);
                    context.set_block(placement_pos, state);
                }
            }
            // `AttachedToLogsDecorator.place` (`AttachedToLogsDecorator`).
            TreeDecorator::AttachedToLogs {
                probability,
                block_provider,
                directions,
            } => {
                let logs = shuffled_copy(&context.logs, context.random);
                for log_pos in logs {
                    let direction = directions
                        [context.random.next_int_bound(directions.len() as i32) as usize];
                    let placement_pos = log_pos.relative(direction);
                    if context.random.next_float() <= *probability && context.is_air(placement_pos)
                    {
                        let state =
                            block_provider.get_state(context.level, context.random, placement_pos);
                        context.set_block(placement_pos, state);
                    }
                }
            }
            // `ShelfMushroomDecorator.place` (`ShelfMushroomDecorator`).
            TreeDecorator::ShelfMushroom { probability } => {
                if context.random.next_float() >= *probability {
                    return;
                }
                if context.logs.is_empty() {
                    return;
                }
                let logs = context.logs.clone();
                let fallen = logs[0].y == logs[logs.len() - 1].y;
                if fallen {
                    // `placeOnFallenLog` (`ShelfMushroomDecorator`).
                    let axis_x = logs[0].x != logs[logs.len() - 1].x;
                    let directions = if axis_x {
                        [Direction::North, Direction::South]
                    } else {
                        [Direction::East, Direction::West]
                    };
                    for log_pos in logs {
                        for facing in directions {
                            if !(context.random.next_float() > PER_SIDE_PLACEMENT_CHANCE) {
                                shelf_mushroom_on_fallen(context, log_pos, facing);
                            }
                        }
                    }
                } else {
                    // `placeOnStandingTree` (`ShelfMushroomDecorator`).
                    let first = Direction::get_random_horizontal(context.random);
                    let directions = [first, first.get_clockwise()];
                    let tree_base_y = logs[0].y;
                    for log_pos in logs {
                        let dy = log_pos.y - tree_base_y;
                        if !(1..=4).contains(&dy) {
                            continue;
                        }
                        for facing in directions {
                            if !(context.random.next_float() > PER_SIDE_PLACEMENT_CHANCE)
                                && shelf_mushroom_on_standing(context, log_pos, facing)
                            {
                                break;
                            }
                        }
                    }
                }
            }
            // `PaleMossDecorator.place` (`PaleMossDecorator`).
            TreeDecorator::PaleMoss {
                leaves_probability,
                trunk_probability,
                ground_probability,
            } => {
                let logs = shuffled_copy(&context.logs, context.random);
                if logs.is_empty() {
                    return;
                }
                let origin = *logs
                    .iter()
                    .min_by_key(|pos| pos.y)
                    .expect("non-empty logs");
                if context.random.next_float() < *ground_probability {
                    // `VegetationFeatures.PALE_MOSS_PATCH.value().place(level,
                    // generator, random, origin.above(1))` (`PaleMossDecorator`).
                    let feature = context
                        .registry
                        .configured_by_id("minecraft:pale_moss_patch");
                    if let Some(feature) = feature {
                        let level = &mut *context.level;
                        let random = &mut *context.random;
                        feature.place_configured(
                            level,
                            context.worldgen,
                            context.registry,
                            random,
                            origin.above(1),
                        );
                    }
                }
                let logs = context.logs.clone();
                for pos in logs {
                    if context.random.next_float() < *trunk_probability {
                        let down = pos.below(1);
                        if context.is_air(down) {
                            add_moss_hanger(context, down);
                        }
                    }
                }
                let leaves = context.leaves.clone();
                for pos in leaves {
                    if context.random.next_float() < *leaves_probability {
                        let down = pos.below(1);
                        if context.is_air(down) {
                            add_moss_hanger(context, down);
                        }
                    }
                }
            }
        }
    }
}

/// `LeaveVineDecorator.addHangingVine` (`LeaveVineDecorator`).
fn add_hanging_vine(context: &mut TreeDecoratorContext, pos: BlockPos, direction: Direction) {
    context.place_vine(pos, direction);
    let mut below = pos.below(1);
    let mut max_dir = 4;
    while context.is_air(below) && max_dir > 0 {
        context.place_vine(below, direction);
        below = below.below(1);
        max_dir -= 1;
    }
}

/// `PaleMossDecorator.addMossHanger` (`PaleMossDecorator`).
fn add_moss_hanger(context: &mut TreeDecoratorContext, mut pos: BlockPos) {
    while context.is_air(pos.below(1)) && !(context.random.next_float() < 0.5) {
        let state = set_prop(
            crate::feature::blocks::block("minecraft:pale_hanging_moss"),
            "tip",
            "false",
        );
        context.set_block(pos, state);
        pos = pos.below(1);
    }
    let state = set_prop(
        crate::feature::blocks::block("minecraft:pale_hanging_moss"),
        "tip",
        "true",
    );
    context.set_block(pos, state);
}

/// `AlterGroundDecorator.placeCircle` + `placeBlockAt`
/// (`AlterGroundDecorator`).
fn alter_ground_circle(
    context: &mut TreeDecoratorContext,
    provider: &BlockStateProvider,
    pos: BlockPos,
) {
    for xx in -2..=2 {
        for zz in -2..=2 {
            if (xx as i32).abs() != 2 || (zz as i32).abs() != 2 {
                let mut dy = 2;
                let target = pos.offset(xx, 0, zz);
                while dy >= -3 {
                    let cursor = target.offset(0, dy, 0);
                    let replace_with =
                        provider.get_optional_state(context.level, context.random, cursor);
                    if let Some(state) = replace_with {
                        context.set_block(cursor, state);
                        break;
                    }
                    if !context.is_air(cursor) && dy < 0 {
                        break;
                    }
                    dy -= 1;
                }
            }
        }
    }
}

/// `TreeFeature.getLowestTrunkOrRootOfTree` (`TreeFeature`).
pub fn lowest_trunk_or_root(context: &TreeDecoratorContext) -> Vec<BlockPos> {
    let mut block_positions = Vec::new();
    if context.roots.is_empty() {
        block_positions.extend_from_slice(&context.logs);
    } else if !context.logs.is_empty() && context.roots[0].y == context.logs[0].y {
        block_positions.extend_from_slice(&context.logs);
        block_positions.extend_from_slice(&context.roots);
    } else {
        block_positions.extend_from_slice(&context.roots);
    }
    block_positions
}

/// `Util.shuffle` (`Util`).
pub fn shuffle<T>(list: &mut [T], random: &mut dyn Rng) {
    let size = list.len();
    if size <= 1 {
        return;
    }
    let mut i = size;
    while i > 1 {
        let j = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, j);
        i -= 1;
    }
}

/// `Util.shuffledCopy` (`Util`).
pub fn shuffled_copy<T: Clone>(list: &[T], random: &mut dyn Rng) -> Vec<T> {
    let mut copy = list.to_vec();
    shuffle(&mut copy, random);
    copy
}

/// `BlockPos.betweenClosed(a, b)` (`BlockPos`, iterator at
/// `BlockPos`): per-axis min/max, then `x` fastest, `y`, `z`
/// slowest. `AttachedToLeavesDecorator` draws per cell, so the order
/// binds the RNG to cells.
fn between_closed(a: BlockPos, b: BlockPos) -> Vec<BlockPos> {
    let (min_x, min_y, min_z) = (a.x.min(b.x), a.y.min(b.y), a.z.min(b.z));
    let width = a.x.max(b.x) - min_x + 1;
    let height = a.y.max(b.y) - min_y + 1;
    let depth = a.z.max(b.z) - min_z + 1;
    (0..width * height * depth)
        .map(|index| {
            let x = index % width;
            let slice = index / width;
            BlockPos::new(min_x + x, min_y + slice % height, min_z + slice / height)
        })
        .collect()
}

fn relative_n(pos: BlockPos, direction: Direction, n: i32) -> BlockPos {
    let (dx, dy, dz) = direction.step();
    pos.offset(dx * n, dy * n, dz * n)
}

#[cfg(test)]
mod between_closed_tests {
    use super::*;

    /// `BlockPos.betweenClosed` (`BlockPos`) visits x fastest, then
    /// y, then z; the port's old x-outer order gave a different cell sequence.
    #[test]
    fn between_closed_walks_x_fastest_then_y_then_z() {
        let cells: Vec<(i32, i32, i32)> = between_closed(BlockPos::new(0, 0, 0), BlockPos::new(1, 1, 1))
            .iter()
            .map(|p| (p.x, p.y, p.z))
            .collect();
        assert_eq!(
            cells,
            vec![(0, 0, 0), (1, 0, 0), (0, 1, 0), (1, 1, 0), (0, 0, 1), (1, 0, 1), (0, 1, 1), (1, 1, 1)]
        );
    }
}

/// `BeehiveDecorator.place` with lazy `leaves` sorting: on the 99.8% of trees
/// where the probability roll fails, `raw_foliage` is never Java-hashed or sorted.
pub(crate) fn place_beehive_lazy(
    context: &mut TreeDecoratorContext,
    probability: f32,
    raw_foliage: &[BlockPos],
) {
    if context.logs.is_empty() || context.random.next_float() >= probability {
        return;
    }
    if context.leaves.is_empty() && !raw_foliage.is_empty() {
        context.leaves = crate::feature::tree::sorted_by_y(raw_foliage);
    }
    let logs = context.logs.clone();
    let hive_y = if !context.leaves.is_empty() {
        (context.leaves[0].y - 1).max(logs[0].y + 1)
    } else {
        (logs[0].y + 1 + context.random.next_int_bound(3)).min(logs[logs.len() - 1].y)
    };
    const SPAWN_DIRECTIONS: [Direction; 3] = [Direction::East, Direction::South, Direction::West];
    let mut hive_placements: Vec<BlockPos> = Vec::new();
    for pos in &logs {
        if pos.y == hive_y {
            for direction in SPAWN_DIRECTIONS {
                hive_placements.push(pos.relative(direction));
            }
        }
    }
    if hive_placements.is_empty() {
        return;
    }
    shuffle(&mut hive_placements, context.random);
    let hive_pos = hive_placements.into_iter().find(|pos| {
        context.is_air(*pos) && context.is_air(pos.relative(Direction::South))
    });
    if let Some(hive_pos) = hive_pos {
        let mut state = crate::feature::blocks::block("minecraft:bee_nest");
        state = set_prop(state, "facing", Direction::South.name());
        context.set_block(hive_pos, state);
        if let Some(nest) = context.level.block_entity_nbt_mut(hive_pos) {
            let num_bees = 2 + context.random.next_int_bound(2);
            let mut bees = Vec::with_capacity(num_bees as usize);
            for _ in 0..num_bees {
                let mut entity_data = mc_nbt::Compound::new();
                entity_data.put_str("id", "minecraft:bee");
                let mut occupant = mc_nbt::Compound::new();
                occupant.put_compound("entity_data", entity_data);
                occupant.put_int("ticks_in_hive", context.random.next_int_bound(599));
                occupant.put_int("min_ticks_in_hive", 600);
                bees.push(mc_nbt::Tag::Compound(occupant));
            }
            nest.put_list("bees", mc_nbt::List::from_vec(bees));
        }
    }
}

/// `BlockBehaviour.BlockStateBase.isSolidRender` used by
/// `PlaceOnGroundDecorator` (`PlaceOnGroundDecorator`).
fn pos_state_solid_render(context: &TreeDecoratorContext, pos: BlockPos) -> bool {
    context.level.get_block_state(pos).physics().solid_render
}


/// `ShelfMushroomDecorator.PER_SIDE_PLACEMENT_CHANCE`
/// (`ShelfMushroomDecorator`).
const PER_SIDE_PLACEMENT_CHANCE: f32 = 0.25;

/// `tryPlaceMushroomOnStandingTree`
/// (`ShelfMushroomDecorator`).
fn shelf_mushroom_on_standing(
    context: &mut TreeDecoratorContext,
    log_pos: BlockPos,
    facing: Direction,
) -> bool {
    let (dx, _, dz) = facing.step();
    let mushroom_pos = log_pos.offset(dx, 0, dz);
    if !shelf_mushroom_replaceable(context, mushroom_pos) {
        return false;
    }
    if context.check_block(
        mushroom_pos.offset(0, -1, 0),
        &|state| crate::feature::blocks::is_block(state, "minecraft:shelf_mushroom"),
    ) {
        return false;
    }
    place_shelf_mushroom(context, mushroom_pos, facing);
    true
}

/// `tryPlaceMushroomOnFallenTree`
/// (`ShelfMushroomDecorator`).
fn shelf_mushroom_on_fallen(
    context: &mut TreeDecoratorContext,
    log_pos: BlockPos,
    facing: Direction,
) {
    let (dx, _, dz) = facing.step();
    let mushroom_pos = log_pos.offset(dx, 0, dz);
    if !shelf_mushroom_replaceable(context, mushroom_pos) {
        return;
    }
    if !has_horizontal_shelf_mushroom(context, mushroom_pos)
        && !has_horizontal_shelf_mushroom(context, log_pos)
    {
        place_shelf_mushroom(context, mushroom_pos, facing);
    }
}

/// `isBlockReplaceableWithShelfMushroom`
/// (`ShelfMushroomDecorator`).
fn shelf_mushroom_replaceable(context: &TreeDecoratorContext, pos: BlockPos) -> bool {
    context.is_replaceable(pos) && !context.is_water_or_water_nearby(pos)
}

/// `placeMushroom` (`ShelfMushroomDecorator`).
fn place_shelf_mushroom(context: &mut TreeDecoratorContext, pos: BlockPos, facing: Direction) {
    // `random.nextInt(2)` is drawn before the state is built.
    let age = context.random.next_int_bound(2);
    let base = crate::feature::blocks::default_state("minecraft:shelf_mushroom");
    let state = crate::feature::blocks::set_props(
        base,
        &[("age", if age == 0 { "0" } else { "1" }), ("facing", facing.name())],
    );
    context.set_block(pos, state);
}

/// `hasHorizontallyAdjacentShelfMushroom`
/// (`ShelfMushroomDecorator`).
fn has_horizontal_shelf_mushroom(context: &TreeDecoratorContext, pos: BlockPos) -> bool {
    for dir in Direction::PLANE_HORIZONTAL {
        let (dx, _, dz) = dir.step();
        if context.check_block(
            pos.offset(dx, 0, dz),
            &|state| crate::feature::blocks::is_block(state, "minecraft:shelf_mushroom"),
        ) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod beehive_tests {
    use super::*;
    use crate::feature::{FluidState, HeightmapType};
    use mc_nbt::Compound;
    use mc_random::RandomSource;
    use std::collections::HashMap;

    /// A level holding blocks and `{id,x,y,z}` skeleton block entities, as `WorldGenRegion.getBlockEntity` creates
    /// them for a placed bee nest (`WorldGenRegion`).
    #[derive(Default)]
    struct Level {
        blocks: HashMap<(i32, i32, i32), BlockState>,
        block_entities: HashMap<(i32, i32, i32), Compound>,
    }

    impl FeatureLevel for Level {
        fn get_block_state(&self, pos: BlockPos) -> BlockState {
            self.blocks.get(&(pos.x, pos.y, pos.z)).copied().unwrap_or(BlockState::AIR)
        }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
            FluidState::EMPTY
        }
        fn set_block(&mut self, pos: BlockPos, state: BlockState, _flags: i32) -> bool {
            self.blocks.insert((pos.x, pos.y, pos.z), state);
            true
        }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool {
            true
        }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
            unreachable!()
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height(&self) -> i32 {
            384
        }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
        fn get_biome(&self, _pos: BlockPos) -> u16 {
            0
        }
        fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut Compound> {
            let key = (pos.x, pos.y, pos.z);
            let state = self.get_block_state(pos);
            if !crate::feature::blocks::is_block(state, "minecraft:bee_nest") {
                return None;
            }
            Some(self.block_entities.entry(key).or_insert_with(|| {
                let mut tag = Compound::new();
                tag.put_str("id", "minecraft:beehive");
                tag
            }))
        }
    }

    fn run(seed: i64) -> (Level, RandomSource) {
        let mut level = Level::default();
        let log = crate::feature::blocks::block("minecraft:oak_log");
        let logs: Vec<BlockPos> = (64..70).map(|y| BlockPos::new(0, y, 0)).collect();
        for pos in &logs {
            level.blocks.insert((pos.x, pos.y, pos.z), log);
        }
        let leaves = vec![BlockPos::new(0, 69, 0)];
        let mut random = RandomSource::create(seed);
        let worldgen = crate::feature::WorldgenContext {
            min_y: -64,
            gen_depth: 384,
            sea_level: 63,
            seed,
            use_legacy_random: false,
            climates: std::sync::Arc::from(Vec::new()),
        };
        {
            let mut context = TreeDecoratorContext {
                level: &mut level,
                random: &mut random,
                logs,
                leaves,
                roots: Vec::new(),
                decorations: Vec::new(),
                flags: 19,
                worldgen: &worldgen,
                registry: crate::feature::registry::registry(),
            };
            TreeDecorator::Beehive { probability: 1.0 }.place(&mut context);
        }
        (level, random)
    }

    /// `BeehiveDecorator.place` (`BeehiveDecorator`): `2 + nextInt(2)` occupants, each
    /// `Occupant.create(nextInt(599))` = a bare bee with `minTicksInHive` 600 (`BeehiveBlockEntity`),
    /// saved under `bees` (`BeehiveBlockEntity`, `Occupant.CODEC`).
    #[test]
    fn a_generated_bee_nest_holds_two_or_three_bees() {
        let (level, _) = run(4);
        assert_eq!(level.block_entities.len(), 1, "one nest block entity");
        let tag = level.block_entities.values().next().unwrap();
        let bees = tag.get_list("bees").expect("the nest stores its occupants");
        assert!((2..=3).contains(&bees.len()), "2 + nextInt(2) bees, got {}", bees.len());
        for bee in bees.iter() {
            let bee = bee.as_compound().unwrap();
            assert_eq!(bee.get_compound("entity_data").and_then(|e| e.get_str("id")), Some("minecraft:bee"));
            assert_eq!(bee.get_int("min_ticks_in_hive"), Some(600));
            let ticks = bee.get_int("ticks_in_hive").unwrap();
            assert!((0..599).contains(&ticks), "nextInt(599), got {ticks}");
        }
    }
}
