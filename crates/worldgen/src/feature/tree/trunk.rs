//! `feature/trunkplacers/**` ports (`TrunkPlacer`, `TrunkPlacerType`
//! and every concrete placer).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::BlockSet;
use crate::feature::providers::IntProvider;
use crate::feature::tree::foliage::FoliageAttachment;
use crate::feature::tree::{valid_tree_pos, TreePlacement};
use crate::feature::{Direction, FeatureLevel, PosExt, Rng};

/// `TrunkPlacer` (`TrunkPlacer`) — the shared
/// `base_height`/`height_rand_a`/`height_rand_b` parts plus the concrete kind.
#[derive(Clone, Debug)]
pub struct TrunkPlacer {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    pub kind: TrunkKind,
}

/// `TrunkPlacerType` (`TrunkPlacerType`).
#[derive(Clone, Debug)]
pub enum TrunkKind {
    /// `StraightTrunkPlacer` (`StraightTrunkPlacer`).
    Straight,
    /// `ForkingTrunkPlacer` (`ForkingTrunkPlacer`).
    Forking,
    /// `GiantTrunkPlacer` (`GiantTrunkPlacer`).
    Giant,
    /// `MegaJungleTrunkPlacer` (`MegaJungleTrunkPlacer`).
    MegaJungle,
    /// `DarkOakTrunkPlacer` (`DarkOakTrunkPlacer`).
    DarkOak,
    /// `FancyTrunkPlacer` (`FancyTrunkPlacer`).
    Fancy,
    /// `BendingTrunkPlacer` (`BendingTrunkPlacer`).
    Bending {
        min_height_for_leaves: i32,
        bend_length: IntProvider,
    },
    /// `UpwardsBranchingTrunkPlacer` (`UpwardsBranchingTrunkPlacer`).
    UpwardsBranching {
        extra_branch_steps: IntProvider,
        place_branch_per_log_probability: f32,
        extra_branch_length: IntProvider,
        can_grow_through: BlockSet,
    },
    /// `PoplarTrunkPlacer` (`PoplarTrunkPlacer`), new in 26.3: a
    /// straight trunk with a fan of sideways branch logs just below the
    /// foliage.
    Poplar {
        trunk_height_above_branches: IntProvider,
        branch_amount: IntProvider,
    },
    /// `CherryTrunkPlacer` (`CherryTrunkPlacer`).
    Cherry {
        branch_count: IntProvider,
        branch_horizontal_length: IntProvider,
        branch_start_offset_from_top: (i32, i32),
        branch_end_offset_from_top: IntProvider,
    },
}

impl TrunkPlacer {
    /// `TrunkPlacer.CODEC` dispatch (`TrunkPlacer`).
    pub fn parse(v: &Value) -> TrunkPlacer {
        let base_height = v["base_height"].as_i64().unwrap() as i32;
        let height_rand_a = v["height_rand_a"].as_i64().unwrap() as i32;
        let height_rand_b = v["height_rand_b"].as_i64().unwrap() as i32;
        let kind = match v["type"].as_str().unwrap() {
            "minecraft:straight_trunk_placer" => TrunkKind::Straight,
            "minecraft:forking_trunk_placer" => TrunkKind::Forking,
            "minecraft:giant_trunk_placer" => TrunkKind::Giant,
            "minecraft:mega_jungle_trunk_placer" => TrunkKind::MegaJungle,
            "minecraft:dark_oak_trunk_placer" => TrunkKind::DarkOak,
            "minecraft:fancy_trunk_placer" => TrunkKind::Fancy,
            "minecraft:bending_trunk_placer" => TrunkKind::Bending {
                min_height_for_leaves: v["min_height_for_leaves"].as_i64().unwrap_or(1) as i32,
                bend_length: IntProvider::parse(&v["bend_length"]),
            },
            "minecraft:upwards_branching_trunk_placer" => TrunkKind::UpwardsBranching {
                extra_branch_steps: IntProvider::parse(&v["extra_branch_steps"]),
                place_branch_per_log_probability: v["place_branch_per_log_probability"]
                    .as_f64()
                    .unwrap() as f32,
                extra_branch_length: IntProvider::parse(&v["extra_branch_length"]),
                can_grow_through: BlockSet::parse(&v["can_grow_through"]),
            },
            // `PoplarTrunkPlacer.CODEC` (`PoplarTrunkPlacer`).
            "minecraft:poplar_trunk_placer" => TrunkKind::Poplar {
                trunk_height_above_branches: IntProvider::parse(
                    &v["trunk_height_above_branches"],
                ),
                branch_amount: IntProvider::parse(&v["branch_amount"]),
            },
            "minecraft:cherry_trunk_placer" => TrunkKind::Cherry {
                branch_count: IntProvider::parse(&v["branch_count"]),
                branch_horizontal_length: IntProvider::parse(&v["branch_horizontal_length"]),
                branch_start_offset_from_top: (
                    v["branch_start_offset_from_top"]["min_inclusive"].as_i64().unwrap() as i32,
                    v["branch_start_offset_from_top"]["max_inclusive"].as_i64().unwrap() as i32,
                ),
                branch_end_offset_from_top: IntProvider::parse(&v["branch_end_offset_from_top"]),
            },
            other => panic!("unimplemented trunk_placer {other}"),
        };
        TrunkPlacer {
            base_height,
            height_rand_a,
            height_rand_b,
            kind,
        }
    }

    /// `TrunkPlacer.getTreeHeight` (`TrunkPlacer`).
    pub fn get_tree_height(&self, random: &mut dyn Rng) -> i32 {
        self.base_height
            + random.next_int_bound(self.height_rand_a + 1)
            + random.next_int_bound(self.height_rand_b + 1)
    }

    /// `TrunkPlacer.validTreePos` (`TrunkPlacer`) with the
    /// `UpwardsBranchingTrunkPlacer` override
    /// (`UpwardsBranchingTrunkPlacer`): the mangrove trunk also
    /// grows through `can_grow_through` blocks.
    pub fn valid_tree_pos(&self, level: &dyn FeatureLevel, pos: BlockPos) -> bool {
        if let TrunkKind::UpwardsBranching {
            can_grow_through, ..
        } = &self.kind
        {
            if can_grow_through.matches_state(level.get_block_state(pos)) {
                return true;
            }
        }
        valid_tree_pos(level, pos)
    }

    /// `TrunkPlacer.isFree` (`TrunkPlacer`): `validTreePos` (the
    /// override above) or a `#minecraft:logs` block.
    pub fn is_free(&self, level: &dyn FeatureLevel, pos: BlockPos) -> bool {
        self.valid_tree_pos(level, pos)
            || crate::feature::blocks::is_in_tag(level.get_block_state(pos), "minecraft:logs")
    }

    /// `TrunkPlacer.placeTrunk` (`TrunkPlacer`) for every concrete
    /// placer; returns the foliage attachments in vanilla order.
    pub fn place_trunk(
        &self,
        p: &mut TreePlacement,
        tree_height: i32,
        origin: BlockPos,
    ) -> Vec<FoliageAttachment> {
        match &self.kind {
            TrunkKind::Straight => {
                // `StraightTrunkPlacer.placeTrunk` (`StraightTrunkPlacer`).
                place_below_trunk_block(p, origin.below(1));
                for y in 0..tree_height {
                    place_log(p, origin.above(y), &AxisModifier::None);
                }
                vec![FoliageAttachment::new(origin.above(tree_height), 0, false)]
            }
            TrunkKind::Forking => {
                // `ForkingTrunkPlacer.placeTrunk` (`ForkingTrunkPlacer`).
                place_below_trunk_block(p, origin.below(1));
                let mut attachments = Vec::new();
                let lean_direction = Direction::get_random_horizontal(p.random);
                let lean_height = tree_height - p.random.next_int_bound(4) - 1;
                let mut lean_steps = 3 - p.random.next_int_bound(3);
                let mut tx = origin.x;
                let mut tz = origin.z;
                let mut ey: Option<i32> = None;
                for yo in 0..tree_height {
                    let yy = origin.y + yo;
                    if yo >= lean_height && lean_steps > 0 {
                        tx += lean_direction.step().0;
                        tz += lean_direction.step().2;
                        lean_steps -= 1;
                    }
                    if place_log(p, BlockPos::new(tx, yy, tz), &AxisModifier::None) {
                        ey = Some(yy + 1);
                    }
                }
                if let Some(ey) = ey {
                    attachments.push(FoliageAttachment::new(BlockPos::new(tx, ey, tz), 1, false));
                }
                let mut tx = origin.x;
                let mut tz = origin.z;
                let branch_direction = Direction::get_random_horizontal(p.random);
                if branch_direction != lean_direction {
                    let branch_pos = lean_height - p.random.next_int_bound(2) - 1;
                    let mut branch_steps = 1 + p.random.next_int_bound(3);
                    let mut ey: Option<i32> = None;
                    let mut yo = branch_pos;
                    while yo < tree_height && branch_steps > 0 {
                        if yo >= 1 {
                            let yy = origin.y + yo;
                            tx += branch_direction.step().0;
                            tz += branch_direction.step().2;
                            if place_log(p, BlockPos::new(tx, yy, tz), &AxisModifier::None) {
                                ey = Some(yy + 1);
                            }
                        }
                        yo += 1;
                        branch_steps -= 1;
                    }
                    if let Some(ey) = ey {
                        attachments.push(FoliageAttachment::new(BlockPos::new(tx, ey, tz), 0, false));
                    }
                }
                attachments
            }
            // `PoplarTrunkPlacer.placeTrunk` (`PoplarTrunkPlacer`):
            // the branch directions are re-shuffled on every y, so the RNG
            // draws for all six directions happen per log.
            TrunkKind::Poplar {
                trunk_height_above_branches,
                branch_amount,
            } => {
                place_below_trunk_block(p, origin.below(1));
                let up_to_branches = tree_height - trunk_height_above_branches.sample(p.random);
                for y in 0..tree_height {
                    place_log(p, origin.above(y), &AxisModifier::None);
                    let mut directions = crate::feature::Direction::VALUES.to_vec();
                    crate::feature::tree::decorators::shuffle(&mut directions, p.random);
                    let horizontal: Vec<crate::feature::Direction> = directions
                        .into_iter()
                        .filter(|d| d.axis() != crate::feature::Axis::Y)
                        .collect();
                    if up_to_branches - 1 == y {
                        let branches = branch_amount.sample(p.random);
                        for x in 0..branches {
                            let direction = horizontal[x as usize];
                            let (dx, _, dz) = direction.step();
                            let pos = origin.above(y).offset(dx, 0, dz);
                            place_log(p, pos, &AxisModifier::Axis(direction.axis()));
                        }
                    }
                }
                vec![FoliageAttachment::new(origin.above(up_to_branches), 0, false)]
            }
            TrunkKind::Giant => {
                // `GiantTrunkPlacer.placeTrunk` (`GiantTrunkPlacer`).
                let below = origin.below(1);
                place_below_trunk_block(p, below);
                place_below_trunk_block(p, below.east(1));
                place_below_trunk_block(p, below.south(1));
                place_below_trunk_block(p, below.south(1).east(1));
                for hh in 0..tree_height {
                    place_log_if_free(p, origin.offset(0, hh, 0));
                    if hh < tree_height - 1 {
                        place_log_if_free(p, origin.offset(1, hh, 0));
                        place_log_if_free(p, origin.offset(1, hh, 1));
                        place_log_if_free(p, origin.offset(0, hh, 1));
                    }
                }
                vec![FoliageAttachment::new(origin.above(tree_height), 0, true)]
            }
            TrunkKind::MegaJungle => {
                // `MegaJungleTrunkPlacer.placeTrunk` (`MegaJungleTrunkPlacer`).
                let mut attachments = self.place_giant_trunk(p, tree_height, origin);
                let mut branch_height = tree_height - 2 - p.random.next_int_bound(4);
                while branch_height > tree_height / 2 {
                    let angle = p.random.next_float() * 6.2831855;
                    let mut bx = 0;
                    let mut bz = 0;
                    for b in 0..5 {
                        bx = (1.5 + crate::mth::cos(angle as f64) as f32 * b as f32) as i32;
                        bz = (1.5 + crate::mth::sin(angle as f64) as f32 * b as f32) as i32;
                        let pos = origin.offset(bx, branch_height - 3 + b / 2, bz);
                        place_log(p, pos, &AxisModifier::None);
                    }
                    attachments.push(FoliageAttachment::new(
                        origin.offset(bx, branch_height, bz),
                        -2,
                        false,
                    ));
                    branch_height -= 2 + p.random.next_int_bound(4);
                }
                attachments
            }
            TrunkKind::DarkOak => {
                // `DarkOakTrunkPlacer.placeTrunk` (`DarkOakTrunkPlacer`).
                let below = origin.below(1);
                place_below_trunk_block(p, below);
                place_below_trunk_block(p, below.east(1));
                place_below_trunk_block(p, below.south(1));
                place_below_trunk_block(p, below.south(1).east(1));
                let lean_direction = Direction::get_random_horizontal(p.random);
                let lean_height = tree_height - p.random.next_int_bound(4);
                let mut lean_steps = 2 - p.random.next_int_bound(3);
                let (x, y, z) = (origin.x, origin.y, origin.z);
                let mut tx = x;
                let mut tz = z;
                let ey = y + tree_height - 1;
                for dy in 0..tree_height {
                    if dy >= lean_height && lean_steps > 0 {
                        tx += lean_direction.step().0;
                        tz += lean_direction.step().2;
                        lean_steps -= 1;
                    }
                    let yy = y + dy;
                    let block_pos = BlockPos::new(tx, yy, tz);
                    if crate::feature::tree::is_air_or_leaves(p.level, block_pos) {
                        place_log(p, block_pos, &AxisModifier::None);
                        place_log(p, block_pos.east(1), &AxisModifier::None);
                        place_log(p, block_pos.south(1), &AxisModifier::None);
                        place_log(p, block_pos.east(1).south(1), &AxisModifier::None);
                    }
                }
                let mut attachments = vec![FoliageAttachment::new(
                    BlockPos::new(tx, ey, tz),
                    0,
                    true,
                )];
                for ox in -1..=2 {
                    for oz in -1..=2 {
                        if (ox < 0 || ox > 1 || oz < 0 || oz > 1)
                            && p.random.next_int_bound(3) <= 0
                        {
                            let length = p.random.next_int_bound(3) + 2;
                            for branch_y in 0..length {
                                place_log(
                                    p,
                                    BlockPos::new(x + ox, ey - branch_y - 1, z + oz),
                                    &AxisModifier::None,
                                );
                            }
                            attachments.push(FoliageAttachment::new(
                                BlockPos::new(x + ox, ey, z + oz),
                                0,
                                false,
                            ));
                        }
                    }
                }
                attachments
            }
            TrunkKind::Fancy => {
                // `FancyTrunkPlacer.placeTrunk` (`FancyTrunkPlacer`).
                let height = tree_height + 2;
                let trunk_height = crate::mth::floor(height as f64 * 0.618);
                place_below_trunk_block(p, origin.below(1));
                let clusters_per_y = fancy_clusters_per_y(height);
                let trunk_top = origin.y + trunk_height;
                let mut relative_y = height - 5;
                let mut foliage_coords: Vec<(FoliageAttachment, i32)> =
                    vec![(FoliageAttachment::new(origin.above(relative_y), 0, false), trunk_top)];
                while relative_y >= 0 {
                    let tree_shape = fancy_tree_shape(height, relative_y);
                    if tree_shape >= 0.0 {
                        for _ in 0..clusters_per_y {
                            let radius = fancy_cluster_radius(tree_shape, p.random.next_float());
                            let angle = fancy_cluster_angle(p.random.next_float());
                            let x = radius * libm::sin(angle) + 0.5;
                            let z = radius * libm::cos(angle) + 0.5;
                            let check_start = origin.offset(
                                crate::mth::floor(x),
                                relative_y - 1,
                                crate::mth::floor(z),
                            );
                            let check_end = check_start.above(5);
                            if make_limb(p, check_start, check_end, false) {
                                let dx = origin.x - check_start.x;
                                let dz = origin.z - check_start.z;
                                let branch_height = check_start.y as f64
                                    - libm::sqrt((dx * dx + dz * dz) as f64) * 0.381;
                                let branch_top = if branch_height > trunk_top as f64 {
                                    trunk_top
                                } else {
                                    branch_height as i32
                                };
                                let check_branch_base = BlockPos::new(origin.x, branch_top, origin.z);
                                if make_limb(p, check_branch_base, check_start, false) {
                                    foliage_coords.push((
                                        FoliageAttachment::new(check_start, 0, false),
                                        check_branch_base.y,
                                    ));
                                }
                            }
                        }
                    }
                    relative_y -= 1;
                }
                make_limb(p, origin, origin.above(trunk_height), true);
                make_fancy_branches(p, height, origin, &foliage_coords);
                let mut attachments = Vec::new();
                for (attachment, branch_base) in &foliage_coords {
                    if trim_branches(height, *branch_base - origin.y) {
                        attachments.push(attachment.clone());
                    }
                }
                attachments
            }
            TrunkKind::Bending {
                min_height_for_leaves,
                bend_length,
            } => {
                // `BendingTrunkPlacer.placeTrunk` (`BendingTrunkPlacer`).
                let direction = Direction::get_random_horizontal(p.random);
                let log_height = tree_height - 1;
                let mut pos = origin;
                place_below_trunk_block(p, pos.below(1));
                let mut foliage_points = Vec::new();
                for i in 0..=log_height {
                    if i + 1 >= log_height + p.random.next_int_bound(2) {
                        pos = pos.relative(direction);
                    }
                    if valid_tree_pos(p.level, pos) {
                        place_log(p, pos, &AxisModifier::None);
                    }
                    if i >= *min_height_for_leaves {
                        foliage_points.push(FoliageAttachment::new(pos, 0, false));
                    }
                    pos = pos.above(1);
                }
                let dir_length = bend_length.sample(p.random);
                for _ in 0..=dir_length {
                    if valid_tree_pos(p.level, pos) {
                        place_log(p, pos, &AxisModifier::None);
                    }
                    foliage_points.push(FoliageAttachment::new(pos, 0, false));
                    pos = pos.relative(direction);
                }
                foliage_points
            }
            TrunkKind::UpwardsBranching {
                extra_branch_steps,
                place_branch_per_log_probability,
                extra_branch_length,
                ..
            } => {
                // `UpwardsBranchingTrunkPlacer.placeTrunk`
                // (`UpwardsBranchingTrunkPlacer`).
                let mut attachments = Vec::new();
                for height_pos in 0..tree_height {
                    let current_height = origin.y + height_pos;
                    let log_pos = BlockPos::new(origin.x, current_height, origin.z);
                    if place_log(p, log_pos, &AxisModifier::None)
                        && height_pos < tree_height - 1
                        && p.random.next_float() < *place_branch_per_log_probability
                    {
                        let branch_dir = Direction::get_random_horizontal(p.random);
                        let branch_len = extra_branch_length.sample(p.random);
                        let branch_pos =
                            0.max(branch_len - extra_branch_length.sample(p.random) - 1);
                        let branch_steps = extra_branch_steps.sample(p.random);
                        place_upwards_branch(
                            p,
                            tree_height,
                            &mut attachments,
                            log_pos,
                            current_height,
                            branch_dir,
                            branch_pos,
                            branch_steps,
                        );
                    }
                    if height_pos == tree_height - 1 {
                        attachments.push(FoliageAttachment::new(
                            BlockPos::new(origin.x, current_height + 1, origin.z),
                            0,
                            false,
                        ));
                    }
                }
                attachments
            }
            TrunkKind::Cherry {
                branch_count,
                branch_horizontal_length,
                branch_start_offset_from_top,
                branch_end_offset_from_top,
            } => {
                // `CherryTrunkPlacer.placeTrunk` (`CherryTrunkPlacer`).
                place_below_trunk_block(p, origin.below(1));
                let (start_min, start_max) = *branch_start_offset_from_top;
                let first_branch_offset =
                    0.max(tree_height - 1 + start_min + p.random.next_int_bound(start_max - start_min + 1));
                let second_branch_offset = 0.max(
                    tree_height - 1
                        + start_min
                        + p.random.next_int_bound(start_max - start_min),
                );
                let mut second_branch_offset = second_branch_offset;
                if second_branch_offset >= first_branch_offset {
                    second_branch_offset += 1;
                }
                let branches = branch_count.sample(p.random);
                let has_middle_branch = branches == 3;
                let has_both_side_branches = branches >= 2;
                let trunk_height = if has_middle_branch {
                    tree_height
                } else if has_both_side_branches {
                    first_branch_offset.max(second_branch_offset) + 1
                } else {
                    first_branch_offset + 1
                };
                for y in 0..trunk_height {
                    place_log(p, origin.above(y), &AxisModifier::None);
                }
                let mut attachments = Vec::new();
                if has_middle_branch {
                    attachments.push(FoliageAttachment::new(origin.above(trunk_height), 0, false));
                }
                let tree_direction = Direction::get_random_horizontal(p.random);
                attachments.push(cherry_generate_branch(
                    p,
                    tree_height,
                    origin,
                    tree_direction,
                    first_branch_offset,
                    first_branch_offset < trunk_height - 1,
                    branch_horizontal_length,
                    branch_end_offset_from_top,
                    true,
                ));
                if has_both_side_branches {
                    attachments.push(cherry_generate_branch(
                        p,
                        tree_height,
                        origin,
                        tree_direction.opposite(),
                        second_branch_offset,
                        second_branch_offset < trunk_height - 1,
                        branch_horizontal_length,
                        branch_end_offset_from_top,
                        true,
                    ));
                }
                attachments
            }
        }
    }

    /// `GiantTrunkPlacer.placeTrunk` reused by the mega-jungle placer.
    fn place_giant_trunk(
        &self,
        p: &mut TreePlacement,
        tree_height: i32,
        origin: BlockPos,
    ) -> Vec<FoliageAttachment> {
        let below = origin.below(1);
        place_below_trunk_block(p, below);
        place_below_trunk_block(p, below.east(1));
        place_below_trunk_block(p, below.south(1));
        place_below_trunk_block(p, below.south(1).east(1));
        for hh in 0..tree_height {
            place_log_if_free(p, origin.offset(0, hh, 0));
            if hh < tree_height - 1 {
                place_log_if_free(p, origin.offset(1, hh, 0));
                place_log_if_free(p, origin.offset(1, hh, 1));
                place_log_if_free(p, origin.offset(0, hh, 1));
            }
        }
        vec![FoliageAttachment::new(origin.above(tree_height), 0, true)]
    }
}

/// The optional `stateModifier` of `TrunkPlacer.placeLog`
/// (`TrunkPlacer`).
pub enum AxisModifier {
    None,
    Axis(crate::feature::Axis),
}

/// `TrunkPlacer.placeBelowTrunkBlock` (`TrunkPlacer`).
pub fn place_below_trunk_block(p: &mut TreePlacement, pos: BlockPos) {
    if let Some(state) = p.below_trunk_state(pos) {
        p.set_trunk(pos, state);
    }
}

/// `TrunkPlacer.placeLog` (`TrunkPlacer`).
///
/// The guard is `this.validTreePos(level, pos)` — the *virtual* call
/// (`TrunkPlacer`), not `TreeFeature.validTreePos`. The two differ
/// for `UpwardsBranchingTrunkPlacer`, whose override also accepts
/// `can_grow_through` blocks (`UpwardsBranchingTrunkPlacer`);
/// the mangrove trunk grows through mud, roots, moss carpet and vine. With
/// the base predicate the first log under a root was refused and the whole
/// trunk sat one block too high (desert-pyramid rect, chunk (-118,9)).
pub fn place_log(p: &mut TreePlacement, pos: BlockPos, modifier: &AxisModifier) -> bool {
    if !p.config.trunk_placer.valid_tree_pos(p.level, pos) {
        return false;
    }
    let mut state: BlockState = p.trunk_state(pos);
    match modifier {
        AxisModifier::None => {}
        AxisModifier::Axis(axis) => {
            if state.property("axis").is_some() {
                state = crate::feature::blocks::set_prop(state, "axis", axis.name());
            }
        }
    }
    p.set_trunk(pos, state);
    true
}

/// `TrunkPlacer.placeLogIfFree` (`TrunkPlacer`).
pub fn place_log_if_free(p: &mut TreePlacement, pos: BlockPos) {
    if p.config.trunk_placer.is_free(p.level, pos) {
        place_log(p, pos, &AxisModifier::None);
    }
}

/// `FancyTrunkPlacer.placeTrunk`'s `clustersPerY` (`FancyTrunkPlacer`):
/// `Math.min(1, Mth.floor(1.382 + Math.pow(1.0 * height / 13.0, 2.0)))`. The
/// `1.382` term makes it 1 for every height; without it trees shorter than 13
/// drew no foliage clusters, so they grew no limbs or branches.
fn fancy_clusters_per_y(height: i32) -> i32 {
    1i32.min(crate::mth::floor(
        1.382 + crate::mth::pow(1.0 * height as f64 / 13.0, 2.0),
    ))
}

/// `FancyTrunkPlacer.treeShape` (`FancyTrunkPlacer`).
fn fancy_tree_shape(height: i32, y: i32) -> f64 {
    if (y as f32) < height as f32 * 0.3 {
        return -1.0;
    }
    let radius = height as f32 / 2.0;
    let adjacent = radius - y as f32;
    let mut distance = crate::mth::sqrt_f32(radius * radius - adjacent * adjacent);
    if adjacent == 0.0 {
        distance = radius;
    } else if adjacent.abs() >= radius {
        return 0.0;
    }
    // `return distance * 0.5F` (`FancyTrunkPlacer`) is shared by the
    // centre row (`adjacent == 0`, `FancyTrunkPlacer`): it gives
    // `radius * 0.5`, not `radius`.
    (distance * 0.5) as f64
}

/// `FancyTrunkPlacer.placeTrunk`'s cluster radius (`FancyTrunkPlacer`):
/// `1.0 * treeShape * (random.nextFloat() + 0.328)`. The `+ 0.328` and the
/// product are double in vanilla; `treeShape` is widened exactly.
fn fancy_cluster_radius(tree_shape: f64, draw: f32) -> f64 {
    tree_shape * (draw as f64 + 0.328)
}

/// `FancyTrunkPlacer.placeTrunk`'s cluster angle (`FancyTrunkPlacer`):
/// `random.nextFloat() * 2.0F * 3.141592653589793`. The `* 2.0F` is a float
/// product; the final multiply by the double pi is in double.
fn fancy_cluster_angle(draw: f32) -> f64 {
    (draw * 2.0f32) as f64 * 3.141592653589793
}

/// `FancyTrunkPlacer.makeLimb` (`FancyTrunkPlacer`).
fn make_limb(p: &mut TreePlacement, start_pos: BlockPos, end_pos: BlockPos, do_place: bool) -> bool {
    if !do_place && start_pos == end_pos {
        return true;
    }
    let delta = end_pos.offset(-start_pos.x, -start_pos.y, -start_pos.z);
    let steps = delta.x.abs().max(delta.y.abs()).max(delta.z.abs());
    let dx = delta.x as f32 / steps as f32;
    let dy = delta.y as f32 / steps as f32;
    let dz = delta.z as f32 / steps as f32;
    for i in 0..=steps {
        let block_pos = start_pos.offset(
            crate::mth::floor_f32(0.5 + i as f32 * dx),
            crate::mth::floor_f32(0.5 + i as f32 * dy),
            crate::mth::floor_f32(0.5 + i as f32 * dz),
        );
        if do_place {
            let axis = log_axis(start_pos, block_pos);
            place_log(p, block_pos, &AxisModifier::Axis(axis));
        } else if !p.config.trunk_placer.is_free(p.level, block_pos) {
            return false;
        }
    }
    true
}

/// `FancyTrunkPlacer.getLogAxis` (`FancyTrunkPlacer`).
fn log_axis(start_pos: BlockPos, block_pos: BlockPos) -> crate::feature::Axis {
    let xdiff = (block_pos.x - start_pos.x).abs();
    let zdiff = (block_pos.z - start_pos.z).abs();
    let maxdiff = xdiff.max(zdiff);
    if maxdiff > 0 {
        if xdiff == maxdiff {
            crate::feature::Axis::X
        } else {
            crate::feature::Axis::Z
        }
    } else {
        crate::feature::Axis::Y
    }
}

/// `FancyTrunkPlacer.trimBranches` (`FancyTrunkPlacer`).
fn trim_branches(height: i32, local_y: i32) -> bool {
    local_y as f64 >= height as f64 * 0.2
}

/// `FancyTrunkPlacer.makeBranches` (`FancyTrunkPlacer`).
fn make_fancy_branches(
    p: &mut TreePlacement,
    height: i32,
    origin: BlockPos,
    foliage_coords: &[(FoliageAttachment, i32)],
) {
    for (attachment, branch_base) in foliage_coords {
        let base_coord = BlockPos::new(origin.x, *branch_base, origin.z);
        if base_coord != attachment.pos && trim_branches(height, *branch_base - origin.y) {
            make_limb(p, base_coord, attachment.pos, true);
        }
    }
}

/// `UpwardsBranchingTrunkPlacer.placeBranch`
/// (`UpwardsBranchingTrunkPlacer`).
#[allow(clippy::too_many_arguments)]
fn place_upwards_branch(
    p: &mut TreePlacement,
    tree_height: i32,
    attachments: &mut Vec<FoliageAttachment>,
    log_pos: BlockPos,
    current_height: i32,
    branch_dir: Direction,
    branch_pos: i32,
    mut branch_steps: i32,
) {
    let mut height_along_branch = current_height + branch_pos;
    let mut log_x = log_pos.x;
    let mut log_z = log_pos.z;
    let mut branch_placement_index = branch_pos;
    while branch_placement_index < tree_height && branch_steps > 0 {
        if branch_placement_index >= 1 {
            let placement_height = current_height + branch_placement_index;
            log_x += branch_dir.step().0;
            log_z += branch_dir.step().2;
            height_along_branch = placement_height;
            if place_log(p, BlockPos::new(log_x, placement_height, log_z), &AxisModifier::None) {
                height_along_branch += 1;
            }
            attachments.push(FoliageAttachment::new(
                BlockPos::new(log_x, placement_height, log_z),
                0,
                false,
            ));
        }
        branch_placement_index += 1;
        branch_steps -= 1;
    }
    if height_along_branch - current_height > 1 {
        let foliage_pos = BlockPos::new(log_x, height_along_branch, log_z);
        attachments.push(FoliageAttachment::new(foliage_pos, 0, false));
        attachments.push(FoliageAttachment::new(foliage_pos.below(1).below(1), 0, false));
    }
}

/// `CherryTrunkPlacer.generateBranch` (`CherryTrunkPlacer`).
#[allow(clippy::too_many_arguments)]
fn cherry_generate_branch(
    p: &mut TreePlacement,
    tree_height: i32,
    origin: BlockPos,
    branch_direction: Direction,
    offset_from_origin: i32,
    middle_continues_upwards: bool,
    branch_horizontal_length: &IntProvider,
    branch_end_offset_from_top: &IntProvider,
    with_axis_modifier: bool,
) -> FoliageAttachment {
    let mut log_pos = origin.offset(0, offset_from_origin, 0);
    let branch_end_pos_offset_from_origin =
        tree_height - 1 + branch_end_offset_from_top.sample(p.random);
    let extend_branch_away_from_trunk =
        middle_continues_upwards || branch_end_pos_offset_from_origin < offset_from_origin;
    let distance_to_trunk =
        branch_horizontal_length.sample(p.random) + if extend_branch_away_from_trunk { 1 } else { 0 };
    let branch_end_pos = BlockPos::new(
        origin.x + branch_direction.step().0 * distance_to_trunk,
        origin.y + branch_end_pos_offset_from_origin,
        origin.z + branch_direction.step().2 * distance_to_trunk,
    );
    let steps_horizontally = if extend_branch_away_from_trunk { 2 } else { 1 };
    let sideways = AxisModifier::Axis(branch_direction.axis());
    let _ = with_axis_modifier; // vanilla always applies the sideways modifier here
    for _ in 0..steps_horizontally {
        log_pos = BlockPos::new(
            log_pos.x + branch_direction.step().0,
            log_pos.y,
            log_pos.z + branch_direction.step().2,
        );
        place_log(p, log_pos, &sideways);
    }
    let vertical_direction = if branch_end_pos.y > log_pos.y {
        Direction::Up
    } else {
        Direction::Down
    };
    loop {
        let distance = (log_pos.x - branch_end_pos.x).abs()
            + (log_pos.y - branch_end_pos.y).abs()
            + (log_pos.z - branch_end_pos.z).abs();
        if distance == 0 {
            return FoliageAttachment::new(branch_end_pos.above(1), 0, false);
        }
        let chance_to_grow_vertically =
            (branch_end_pos.y - log_pos.y).abs() as f32 / distance as f32;
        let grow_vertically = p.random.next_float() < chance_to_grow_vertically;
        if grow_vertically {
            log_pos = log_pos.relative(vertical_direction);
            place_log(p, log_pos, &AxisModifier::None);
        } else {
            log_pos = log_pos.relative(branch_direction);
            place_log(p, log_pos, &sideways);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FancyTrunkPlacer`, evaluated on the 26.2 JVM for heights 3..=40
    /// (`Math.min(1, Mth.floor(1.382 + Math.pow(1.0 * h / 13.0, 2.0)))` is 1 at
    /// every height). The port returned 0 for heights 3..=12.
    #[test]
    fn fancy_clusters_per_y_matches_vanilla() {
        for height in 3..=40 {
            assert_eq!(fancy_clusters_per_y(height), 1, "height {height}");
        }
    }

    /// `FancyTrunkPlacer.treeShape` (`FancyTrunkPlacer`) on the
    /// 26.2 JVM: the float bits for every `y` in `0..=height`. Height 12's
    /// centre row (y = 6) is `radius * 0.5` = 3.0; the port returned 6.0.
    #[test]
    fn fancy_tree_shape_matches_vanilla() {
        let golden: [(i32, &[i32]); 2] = [
            (7, &[-1082130432, -1082130432, -1082130432, 1071494103, 1071494103, 1070228162, 1067238513, 0]),
            (
                12,
                &[
                    -1082130432, -1082130432, -1082130432, -1082130432, 1077216499, 1077760135,
                    1077936128, 1077760135, 1077216499, 1076250337, 1074731965, 1070875541, 0,
                ],
            ),
        ];
        for (height, bits) in golden {
            for (y, want) in bits.iter().enumerate() {
                let got = fancy_tree_shape(height, y as i32) as f32;
                assert_eq!(got.to_bits() as i32, *want, "height {height} y {y}");
            }
        }
    }
    /// `FancyTrunkPlacer` on the 26.2 JVM: `1.0 * treeShape *
    /// (nextFloat() + 0.328)` and `nextFloat() * 2.0F * PI`, for float draws
    /// 0.1234567-ish and 0.5 and tree shapes 0.5, 1.0, 2.25, 3.0. The sum and
    /// the final product are double in vanilla; the port summed in f32.
    #[test]
    fn fancy_cluster_radius_and_angle_match_vanilla() {
        let radius_cases: [(u32, f32, u64); 7] = [
            (1039980254, 0.5, 4597300741223588299),
            (1039980254, 1.0, 4601804340850958795),
            (1039980254, 2.25, 4607253474697489154),
            (1039980254, 3.0, 4608778359872436568),
            (1056964608, 0.5, 4601129580900831462),
            (1056964608, 1.0, 4605633180528201958),
            (1056964608, 2.25, 4611069025278438147),
        ];
        for (draw_bits, shape, want) in radius_cases {
            let got = fancy_cluster_radius(shape as f64, f32::from_bits(draw_bits));
            assert_eq!(got.to_bits(), want, "draw {draw_bits:#x} shape {shape}");
        }
        let angle_cases: [(u32, u64); 2] = [(1039980254, 4605162116020928628), (0, 0)];
        for (draw_bits, want) in angle_cases {
            let got = fancy_cluster_angle(f32::from_bits(draw_bits));
            assert_eq!(got.to_bits(), want, "angle draw {draw_bits:#x}");
        }
    }
}

