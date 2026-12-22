//! The exit side of a Nether portal trip: `NetherPortalBlock.getPortalDestination`
//! (`NetherPortalBlock`) and `getDimensionTransitionFromExit` /
//! `createDimensionTransition` (`NetherPortalBlock`), plus the portal
//! transition time (`NetherPortalBlock`).
//!
//! The server and the parity probe both run these over a destination level's
//! [`World`]; the find-or-create step that needs the level's POI store and block
//! writes stays with the caller (`forcer::find_closest_portal_position`,
//! `forcer::create_portal`).

use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::{AabbExt, BlockGetter};
use rustc_hash::FxHashMap;

use crate::border::WorldBorderState;
use crate::dimension::DimensionSpec;
use crate::portal::shape::{self, Axis, FoundRectangle};
use crate::state::World;

/// `NetherPortalBlock.getPortalDestination` (`NetherPortalBlock`): the
/// traveller's position scaled by `DimensionType.getTeleportationScale` and clamped
/// to the destination's border, the approximate exit the forcer searches from.
pub fn approximate_exit(border: &WorldBorderState, from: DimensionSpec, to: DimensionSpec, pos: Vec3) -> BlockPos {
    let scale = DimensionSpec::teleportation_scale(from, to);
    border.clamp_to_bounds(pos.x * scale, pos.y, pos.z * scale)
}

/// `BlockUtil.getLargestRectangleAround(pos, HORIZONTAL_AXIS, 21, Y, 21, same state)` around an
/// existing exit portal block (`NetherPortalBlock`).
pub fn found_exit_rectangle(world: &World, found: BlockPos) -> FoundRectangle {
    let state = world.block_state(found);
    let axis = Axis::of_portal(state).unwrap_or(Axis::X);
    shape::get_largest_rectangle_around(found, axis, 21, Axis::Y, 21, &|p| world.block_state(p) == state)
}

/// `NetherPortalBlock.getDimensionTransitionFromExit` + `createDimensionTransition`
/// (`NetherPortalBlock`): the traveller's offset inside its own portal
/// area, the arrival point on the exit rectangle and the collision-free position.
/// Returns the arrival position (the `TeleportTransition` position) and the output
/// rotation (`outputRotation`: 0 when the two portals share an axis, else 90).
/// `resets_forward_offset` is `Entity.getRelativePortalPosition`'s `LivingEntity` override
/// (see [`shape::entity_relative_position`]): true for players, living entities, boats and minecarts.
pub fn arrival(
    from: &World,
    entry: BlockPos,
    traveller: Vec3,
    dimensions: (f32, f32),
    to: &World,
    to_border: &WorldBorderState,
    exit: FoundRectangle,
    resets_forward_offset: bool,
) -> (Vec3, f32) {
    // Source side: the portal area around the entry block.
    let entry_state = from.block_state(entry);
    let (axis, offset) = match Axis::of_portal(entry_state) {
        Some(axis) => {
            let area = shape::get_largest_rectangle_around(entry, axis, 21, Axis::Y, 21, &|p| from.block_state(p) == entry_state);
            (axis, shape::entity_relative_position(area, axis, (traveller.x, traveller.y, traveller.z), dimensions, resets_forward_offset))
        }
        None => (Axis::X, (0.5, 0.0, 0.0)),
    };
    // Destination side: `createDimensionTransition`.
    let dest_axis = Axis::of_portal(to.block_state(exit.min_corner)).unwrap_or(Axis::X);
    let (x, y, z, output_rotation) = shape::arrival_position(exit, dest_axis, axis, offset, dimensions);
    let target = Vec3::new(x, y, z);
    let pos = find_collision_free_position(to, to_border, target, dimensions.0 as f64, dimensions.1 as f64);
    (pos, output_rotation)
}

/// `PortalShape.findCollisionFreePosition` (`PortalShape`) + `CollisionGetter.findFreePosition`
/// (`CollisionGetter`): the bottom centre of the free position closest to `bottom_center`. The allowed
/// centres are `AABB.ofSize(center, w, 0, w).expandTowards(0, 1, 0).inflate(1e-6)`; the obstacles are the block shapes
/// meeting the search area that lie inside the world border (`CollisionGetter`), each inflated by half the
/// box; `Shapes.join(allowed, obstacles, ONLY_FIRST).closestPointTo(center)` is [`closest_free_point`]. The bottom
/// centre is returned unchanged when the box is wider or taller than 4 (`PortalShape`) or no point is free.
pub fn find_collision_free_position(world: &World, border: &WorldBorderState, bottom_center: Vec3, w: f64, h: f64) -> Vec3 {
    if w > 4.0 || h > 4.0 {
        return bottom_center;
    }
    let half_h = h / 2.0;
    let center = Vec3::new(bottom_center.x, bottom_center.y + half_h, bottom_center.z);
    let eps = 1.0e-6;
    let allowed = Aabb::new(
        center.x - w / 2.0 - eps,
        center.y - eps,
        center.z - w / 2.0 - eps,
        center.x + w / 2.0 + eps,
        center.y + 1.0 + eps,
        center.z + w / 2.0 + eps,
    );
    let search = allowed.inflated(w, h, w);
    let obstacles: Vec<Aabb> = mc_physics::collide::block_collision_shapes(search, &WorldBlocks { world })
        .into_iter()
        .filter(|shape| shape_within_border(border, shape))
        .flatten()
        .map(|b| b.inflated(w / 2.0, h / 2.0, w / 2.0))
        .collect();
    match mc_physics::free_space::closest_free_point(allowed, &obstacles, center) {
        Some(free) => Vec3::new(free.x, free.y - half_h, free.z),
        None => bottom_center,
    }
}

/// `WorldBorder.isWithinBounds(AABB)` (`WorldBorder`) over a block shape's bounds: the union of its boxes,
/// with the max corner pulled in by the vanilla `9.999999747378752E-6`.
fn shape_within_border(border: &WorldBorderState, shape: &[Aabb]) -> bool {
    const EPSILON: f64 = 9.999999747378752E-6;
    let (mut min_x, mut min_z) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_z) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for b in shape {
        min_x = min_x.min(b.min_x);
        min_z = min_z.min(b.min_z);
        max_x = max_x.max(b.max_x);
        max_z = max_z.max(b.max_z);
    }
    border.is_within_xz(min_x, min_z) && border.is_within_xz(max_x - EPSILON, max_z - EPSILON)
}

/// The block shapes of one level as the collision getter of a placement (`CollisionGetter`'s block side).
struct WorldBlocks<'a> {
    world: &'a World,
}

impl BlockGetter for WorldBlocks<'_> {
    fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<Aabb>> {
        self.world.moving_piston(pos).map(|m| m.collision_shape())
    }
}

/// `NetherPortalBlock.getPortalTransitionTime` (`NetherPortalBlock`): a player
/// waits the gamerule matching its invulnerability (`players_nether_portal_creative_delay`
/// when invulnerable, else `..._default_delay`), clamped to `>= 0`; anything else is 0.
pub fn portal_transition_time(rules: &FxHashMap<String, i64>, is_player: bool, invulnerable: bool) -> i32 {
    if !is_player {
        return 0;
    }
    let rule = if invulnerable {
        crate::gamerules::rules::PLAYERS_NETHER_PORTAL_CREATIVE_DELAY
    } else {
        crate::gamerules::rules::PLAYERS_NETHER_PORTAL_DEFAULT_DELAY
    };
    crate::gamerules::get_int(rules, rule).max(0) as i32
}
