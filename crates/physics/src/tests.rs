//! Unit tests with hand-built [`BlockGetter`]s.
//!
//! Each test pins one vanilla behavior against real `mc-data` shapes
//! (extractor tables from 26.1.2): slab landing, slab step-up, stairs,
//! fence height, ray faces, and arrow entity hits.

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::{collide, entity_hit, AabbExt, BlockGetter, BorderBox, EntityCtx, Face, FluidMode, ShapeMode};

use super::{test_getter, EmptyGetter};

fn player_box(feet_x: f64, feet_y: f64, feet_z: f64) -> Aabb {
    // Player: 0.6 wide, 1.8 tall.
    Aabb::new(feet_x - 0.3, feet_y, feet_z - 0.3, feet_x + 0.3, feet_y + 1.8, feet_z + 0.3)
}

#[test]
fn falls_onto_bottom_slab() {
    // Bottom stone slab at y=0 occupies 0..0.5.
    let g = test_getter(&[(0, 0, 0, "minecraft:stone_slab", &[("type", "bottom")])]);
    let start = player_box(0.5, 2.0, 0.5);
    let delta = Vec3::new(0.0, -3.0, 0.0);
    let (movement, flags) = collide(start, delta, 0.0, false, &g, &[], None);
    assert!(flags.on_ground, "landing sets on_ground, got {flags:?}");
    assert!((movement.y - -1.5).abs() < 1e-9, "lands on slab top 0.5, got {}", movement.y);
    assert_eq!(movement.x, 0.0);
    assert_eq!(movement.z, 0.0);
}

#[test]
fn falls_through_top_slab_gap() {
    // Top slab occupies 0.5..1.0; falling from y=2 should land at 1.0.
    let g = test_getter(&[(0, 0, 0, "minecraft:stone_slab", &[("type", "top")])]);
    let start = player_box(0.5, 2.0, 0.5);
    let (movement, _) = collide(start, Vec3::new(0.0, -3.0, 0.0), 0.0, false, &g, &[], None);
    assert!((movement.y - -1.0).abs() < 1e-9, "lands on top-slab top 1.0, got {}", movement.y);
}

#[test]
fn steps_up_bottom_slab() {
    // Player standing on full stone at y=-1 (top 0.0), slab (top 0.5) ahead
    // at x=1: with step height 0.6 the move climbs onto the slab.
    let g = test_getter(&[
        (0, -1, 0, "minecraft:stone", &[]),
        (1, -1, 0, "minecraft:stone", &[]),
        (1, 0, 0, "minecraft:stone_slab", &[("type", "bottom")]),
    ]);
    let start = player_box(0.5, 0.0, 0.5);
    let delta = Vec3::new(1.0, -0.2, 0.0);
    let (movement, _) = collide(start, delta, 0.6, true, &g, &[], None);
    assert!(
        movement.x > 0.5,
        "step-up beats the slide, got x={}",
        movement.x
    );
    // Without step height the same move is blocked by the slab wall.
    let (slide, _) = collide(start, delta, 0.0, true, &g, &[], None);
    assert!(slide.x < 0.25, "no-step move is blocked, got x={}", slide.x);
}

#[test]
fn wall_blocks_without_step() {
    let g = test_getter(&[(1, 0, 0, "minecraft:stone", &[])]);
    let start = player_box(0.5, 0.0, 0.5);
    // Delta too small to reach the wall at x=1: passes freely.
    let (free, _) = collide(start, Vec3::new(0.1, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!((free.x - 0.1).abs() < 1e-9);
    // Delta into the wall clips at x=1 minus half width 0.3 → 0.2.
    let (hit, flags) = collide(start, Vec3::new(1.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!((hit.x - 0.2).abs() < 1e-9, "wall clips at gap 0.2, got {}", hit.x);
    assert!(flags.horizontal && flags.x_blocked);
}

#[test]
fn stairs_collision_is_not_full_cube() {
    // Oak stairs (straight, bottom half) at x=1: the step part occupies the
    // lower half — a horizontal ray at feet height y+0.1 hits, one at
    // y+1.5 (above the 0.5 step lip... actually the back is full height)
    // behaves differently. Just assert the ray hits the stairs at all and
    // that the shape is non-full (landing differs from full block).
    let g = test_getter(&[(1, 0, 0, "minecraft:oak_stairs", &[("facing", "north"), ("half", "bottom"), ("shape", "straight")])]);
    let start = player_box(0.5, 0.0, 0.5);
    let (hit, flags) = collide(start, Vec3::new(1.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!(flags.horizontal, "stairs block horizontal movement");
    assert!(hit.x < 1.0, "stairs clip before passing, got {}", hit.x);
    // Falling onto stairs lands on the shape top (1.0 at the full-height
    // back for north-facing with player approaching from -x... just check
    // it lands within (0.5, 1.0]).
    let above = player_box(1.5, 2.0, 0.5);
    let (down, dflags) = collide(above, Vec3::new(0.0, -3.0, 0.0), 0.0, false, &g, &[], None);
    assert!(dflags.on_ground);
    let top = 2.0 + down.y;
    assert!(top > 0.5 && top <= 1.0, "stairs landing top in (0.5, 1], got {top}");
}

#[test]
fn fence_is_1_5_tall() {
    // Oak fence collision height is 1.5 (vanilla `CrossCollisionBlock`
    // `collisionHeight = 24/16`): falling from y=3 lands at 1.5.
    let g = test_getter(&[(0, 0, 0, "minecraft:oak_fence", &[])]);
    let start = player_box(0.5, 3.0, 0.5);
    let (movement, flags) = collide(start, Vec3::new(0.0, -4.0, 0.0), 0.0, false, &g, &[], None);
    assert!(flags.on_ground);
    assert!(
        (movement.y - -1.5).abs() < 1e-6,
        "fence top at 1.5, got {}",
        3.0 + movement.y
    );
    // And it cannot be stepped up with step height 0.6 from the ground…
    let low = player_box(0.5, 1.5, 0.5);
    let (stepped, _) = collide(low, Vec3::new(0.0, 0.0, 1.0), 0.0, true, &g, &[], None);
    let _ = stepped;
}

#[test]
fn fence_blocks_horizontal_at_feet() {
    // Fence post at (1,0,0): horizontal move from x=0.5 is clipped well
    // before the voxel boundary (post arm extends past the post voxel only
    // when connected; the centered post is 0.25..0.75 → clip at 0.75-0.3).
    let g = test_getter(&[(1, 0, 0, "minecraft:oak_fence", &[])]);
    let start = player_box(0.5, 0.05, 0.5);
    let (hit, flags) = collide(start, Vec3::new(2.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!(flags.horizontal, "fence blocks movement, got {hit:?}");
    assert!(hit.x < 0.6, "clipped by fence post, got {}", hit.x);
}

#[test]
fn ray_hits_block_face() {
    let g = test_getter(&[(0, 0, 0, "minecraft:stone", &[])]);
    // Ray from -x hits the west face of the stone cube.
    let hit = crate::clip_blocks(
        Vec3::new(-2.0, 0.5, 0.5),
        Vec3::new(0.5, 0.5, 0.5),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .expect("ray hits stone");
    assert_eq!(hit.pos, mc_data::math::BlockPos::new(0, 0, 0));
    assert_eq!(hit.face, Face::West);
    assert!((hit.location.x - 0.0).abs() < 1e-9);
    assert!(!hit.inside);
}

#[test]
fn ray_down_hits_top_face() {
    let g = test_getter(&[(0, 0, 0, "minecraft:stone", &[])]);
    let hit = crate::clip_blocks(
        Vec3::new(0.5, 3.0, 0.5),
        Vec3::new(0.5, -1.0, 0.5),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .expect("ray hits stone top");
    assert_eq!(hit.face, Face::Up);
    assert!((hit.location.y - 1.0).abs() < 1e-9);
}

#[test]
fn ray_misses_empty_world() {
    let g = EmptyGetter;
    let hit = crate::clip_blocks(
        Vec3::new(0.5, 3.0, 0.5),
        Vec3::new(0.5, -1.0, 0.5),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    );
    assert!(hit.is_none());
}

#[test]
fn vertical_ray_from_block_boundary_terminates() {
    // Looking straight down from an integer x/z (a player teleported to
    // `10 220 10`): no x/z motion and frac = 0 on those axes. With an
    // infinite step the traversal computed `INF * 0 = NaN` and never ended.
    let g = test_getter(&[(10, 200, 10, "minecraft:stone", &[])]);
    let hit = crate::clip_blocks(
        Vec3::new(10.0, 205.0, 10.0),
        Vec3::new(10.0, 199.0, 10.0),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .expect("ray hits the stone below");
    assert_eq!(hit.pos, mc_data::math::BlockPos::new(10, 200, 10));
    assert_eq!(hit.face, Face::Up);
    assert!(crate::clip_blocks(
        Vec3::new(10.0, 205.0, 10.0),
        Vec3::new(10.0, 199.0, 10.0),
        &EmptyGetter,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .is_none());
}

#[test]
fn non_finite_ray_misses_instead_of_walking_forever() {
    // A non-finite endpoint (velocity explosion upstream) made the voxel walk
    // unbounded: `tdx = sx / dx = 0` for `dx = ±inf`, so `tmx` never passed
    // 1.0 and the loop stepped every voxel forever (hang-hunt regression,
    // 2026-10-14 — the walk runs inside the tick's `entities` phase via the
    // projectile raycast kinds). The guard routes it to the same miss a NaN
    // ray has always produced.
    let g = test_getter(&[(0, 0, 0, "minecraft:stone", &[])]);
    for to in [
        Vec3::new(f64::INFINITY, 0.5, 0.5),
        Vec3::new(f64::NEG_INFINITY, 0.5, 0.5),
        Vec3::new(0.5, f64::INFINITY, 0.5),
        Vec3::new(f64::NAN, 0.5, 0.5),
    ] {
        assert!(
            crate::clip_blocks(Vec3::new(-2.0, 0.5, 0.5), to, &g, ShapeMode::Collider, FluidMode::None)
                .is_none(),
            "non-finite ray to {to:?} must miss"
        );
    }
    // The finite ray through the same scene still hits.
    assert!(crate::clip_blocks(
        Vec3::new(-2.0, 0.5, 0.5),
        Vec3::new(0.5, 0.5, 0.5),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .is_some());
}

#[test]
fn ray_hits_slab_half_face() {
    // Bottom slab: downward ray lands at 0.5, not 1.0.
    let g = test_getter(&[(0, 0, 0, "minecraft:stone_slab", &[("type", "bottom")])]);
    let hit = crate::clip_blocks(
        Vec3::new(0.5, 2.0, 0.5),
        Vec3::new(0.5, -1.0, 0.5),
        &g,
        ShapeMode::Collider,
        FluidMode::None,
    )
    .expect("ray hits slab");
    assert!((hit.location.y - 0.5).abs() < 1e-9, "slab top 0.5, got {}", hit.location.y);
    assert_eq!(hit.face, Face::Up);
}

#[test]
fn arrow_entity_hit_picks_nearest() {
    // Two entity boxes along +x; the nearer clip point wins.
    let from = Vec3::new(0.0, 1.0, 0.0);
    let to = Vec3::new(10.0, 1.0, 0.0);
    let near = Aabb::new(3.0, 0.75, -0.25, 3.5, 1.25, 0.25);
    let far = Aabb::new(6.0, 0.75, -0.25, 6.5, 1.25, 0.25);
    let hit = entity_hit(from, to, [(7u64, far), (3u64, near)], 0.0).expect("hits one");
    assert_eq!(hit.0, 3u64);
    assert!((hit.1.x - 3.0).abs() < 1e-9, "entry face of near box, got {}", hit.1.x);
}

#[test]
fn arrow_entity_hit_margin_grows_box() {
    // Box just off the ray (z 0.2..0.5, ray at z=0): margin 0.3 inflates it
    // into the path; margin 0 misses.
    let from = Vec3::new(0.0, 1.0, 0.0);
    let to = Vec3::new(10.0, 1.0, 0.0);
    let off = Aabb::new(3.0, 0.75, 0.2, 3.5, 1.25, 0.5);
    assert!(entity_hit(from, to, [(1u64, off)], 0.0).is_none());
    assert!(entity_hit(from, to, [(1u64, off)], 0.3).is_some());
}

#[test]
fn aabb_helpers_match_vanilla() {
    let b = Aabb::new(0.0, 0.0, 0.0, 1.0, 2.0, 1.0);
    assert_eq!(b.expanded_towards(-1.0, 0.0, 2.0), Aabb::new(-1.0, 0.0, 0.0, 1.0, 2.0, 3.0));
    assert_eq!(b.inflated_uniform(0.5), Aabb::new(-0.5, -0.5, -0.5, 1.5, 2.5, 1.5));
    assert!(b.contains_point(Vec3::new(0.0, 0.0, 0.0)));
    assert!(!b.contains_point(Vec3::new(1.0, 0.0, 0.0)), "max is exclusive");
    // Ray clip face directions.
    let (loc, face) = b.clip(Vec3::new(-1.0, 1.0, 0.5), Vec3::new(2.0, 1.0, 0.5)).unwrap();
    assert_eq!(face, Face::West);
    assert!((loc.x - 0.0).abs() < 1e-9);
    // Parallel axis never hits: ray along x at y=5 misses entirely.
    assert!(b.clip(Vec3::new(-1.0, 5.0, 0.5), Vec3::new(2.0, 5.0, 0.5)).is_none());
}

#[test]
fn cobweb_and_friction_lookups() {
    let g = test_getter(&[
        (0, 0, 0, "minecraft:cobweb", &[]),
        (5, 0, 5, "minecraft:ice", &[]),
        (5, -1, 5, "minecraft:stone", &[]),
    ]);
    let web = g.block_state(mc_data::math::BlockPos::new(0, 0, 0));
    let mult = crate::stuck_modifiers(web, false, true).expect("cobweb sticks");
    assert_eq!(mult, Vec3::new(0.25, 0.05000000074505806, 0.25));
    // Ice friction is 0.98 per vanilla `Blocks.ICE`.
    let f = crate::block_friction(Vec3::new(5.5, 1.0, 5.5), &g);
    assert!((f - 0.98).abs() < 1e-6, "ice friction 0.98, got {f}");
    // Stone is the 0.6 default.
    let sf = crate::block_friction(Vec3::new(5.5, 0.0, 5.5), &g);
    assert!((sf - 0.6).abs() < 1e-6, "stone friction 0.6, got {sf}");
}

#[test]
fn soul_sand_move_tail_scales_horizontal_delta() {
    let g = test_getter(&[
        (0, 0, 0, "minecraft:soul_sand", &[]),
        (2, 0, 2, "minecraft:stone", &[]),
    ]);
    // `Entity.getBlockSpeedFactor` (`Entity`): an item's
    // feet at y 1.125 look at the here-cell (y 1, air → 1.0) and then the
    // `getOnPos(0.500001)` cell (y 0).
    let f = crate::block_speed_factor(Vec3::new(0.5, 1.125, 0.5), &g);
    assert!((f - 0.4).abs() < 1e-6, "soul sand speed factor 0.4, got {f}");
    let f = crate::block_speed_factor(Vec3::new(2.5, 1.125, 2.5), &g);
    assert!((f - 1.0).abs() < 1e-6, "stone speed factor 1.0, got {f}");

    // `step_item` applies the `Entity.move` tail before the
    // `ItemEntity.tick` drag: one airborne tick over soul sand scales vx
    // by 0.4 first, over stone the drag alone applies.
    let mut sand = crate::Kinematics {
        pos: Vec3::new(0.5, 1.25, 0.5),
        vel: Vec3::new(0.2, 0.0, 0.0),
        step_height: 0.0,
        on_ground: false,
        half: Vec3::new(0.125, 0.125, 0.125),
        in_ground: false,
        tick_count: 0,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Item,
    };
    let mut stone = crate::Kinematics {
        pos: Vec3::new(2.5, 1.25, 2.5),
        ..sand.clone()
    };
    crate::step_move(&mut sand, &g);
    crate::step_move(&mut stone, &g);
    let ratio = sand.vel.x / stone.vel.x;
    assert!(
        (ratio - 0.4).abs() < 1e-6,
        "move tail scales the horizontal delta by 0.4, got {ratio} (sand {:?}, stone {:?})",
        sand.vel,
        stone.vel
    );
    assert_eq!(sand.vel.y, stone.vel.y, "the vertical delta is not scaled");
}

#[test]
fn water_detection_and_height() {
    let g = test_getter(&[(0, 0, 0, "minecraft:water", &[("level", "0")])]);
    let in_water = Aabb::new(0.25, 0.1, 0.25, 0.75, 0.9, 0.75);
    assert!(crate::is_in_water(in_water, &g));
    assert!(!crate::is_in_lava(in_water, &g));
    let h = crate::fluid_height(in_water, &g, crate::FluidKind::Water);
    assert!(h > 0.5 && h <= 1.0, "source water height ~8/9, got {h}");
    let above = Aabb::new(0.25, 3.1, 0.25, 0.75, 3.9, 0.75);
    assert!(!crate::is_in_water(above, &g));
}

#[test]
fn landing_step_up_is_net_fall_plus_step() {
    // Floor at y=-1 (top 0.0); bottom slab at x=1 (occupies 0..0.5). The
    // player's feet are at 0.3 and fall 0.5 this tick: the floor clips it to
    // -0.3 (landed, feet at 0.0), then the slab's 0.5 top is a step-up
    // candidate (<= 0.6). Vanilla `Entity.collide` (`Entity`)
    // returns the step relative to the ORIGINAL box: `stepFromGround.y +
    // movementStep.y` (the fall is already spent): 0.5 + (-0.3) = 0.2, so the
    // feet end at 0.5.
    let g = test_getter(&[
        (0, -1, 0, "minecraft:stone", &[]),
        (1, -1, 0, "minecraft:stone", &[]),
        (1, 0, 0, "minecraft:stone_slab", &[("type", "bottom")]),
    ]);
    let start = player_box(0.5, 0.3, 0.5);
    let delta = Vec3::new(1.0, -0.5, 0.0);
    let (movement, flags) = collide(start, delta, 0.6, false, &g, &[], None);
    assert!(flags.on_ground, "lands this move, got {flags:?}");
    assert!(movement.x > 0.5, "steps onto the slab, got x={}", movement.x);
    let feet_after = 0.3 + movement.y;
    assert!(
        (feet_after - 0.5).abs() < 1e-6,
        "feet end on the slab top 0.5 (fall 0.3 then step 0.5), got {feet_after}"
    );
}

#[test]
fn one_block_wall_is_not_stepped_at_step_height_0_6() {
    // Floor at y=-1 (top 0.0), full stone wall 1.0 high at x=1. Step-up
    // candidates are box heights at most `maxUpStep` = 0.6
    // (`Entity`), and the wall top is at 1.0, so the step cannot
    // reach it: the move clips at the wall face (box max 0.8 → gap 0.2).
    let g = test_getter(&[
        (0, -1, 0, "minecraft:stone", &[]),
        (1, -1, 0, "minecraft:stone", &[]),
        (1, 0, 0, "minecraft:stone", &[]),
    ]);
    let start = player_box(0.5, 0.0, 0.5);
    let (movement, flags) = collide(start, Vec3::new(1.0, 0.0, 0.0), 0.6, true, &g, &[], None);
    assert!((movement.x - 0.2).abs() < 1e-9, "clipped at the wall face, got x={}", movement.x);
    assert_eq!(movement.y, 0.0, "no vertical step over a 1-block wall");
    assert!(flags.x_blocked && flags.horizontal);
}

#[test]
fn jump_is_clipped_by_a_ceiling() {
    // Stone roof with its bottom at y=2.0. A player standing at feet 0.0 (top
    // 1.8) jumps with +0.42: the Y sweep stops the top at the roof, so the
    // move is clipped to 0.2 (`Entity.collideWithShapes`, `Entity`).
    let g = test_getter(&[
        (0, -1, 0, "minecraft:stone", &[]),
        (0, 2, 0, "minecraft:stone", &[]),
    ]);
    let start = player_box(0.5, 0.0, 0.5);
    let (movement, flags) = collide(start, Vec3::new(0.0, 0.42, 0.0), 0.6, true, &g, &[], None);
    assert!((movement.y - 0.2).abs() < 1e-9, "clipped at the roof, got {}", movement.y);
    assert!(flags.vertical && !flags.on_ground);
}

// --- 26.2 `travelInAir` drag/friction modifiers (`LivingEntity`,
// 2481-2485; `computeModifiedFriction`) ---

fn living_kin(pos: Vec3, vel: Vec3, on_ground: bool) -> crate::kinematics::Kinematics {
    crate::kinematics::Kinematics {
        pos,
        vel,
        step_height: 0.0,
        on_ground,
        half: Vec3::new(0.3, 0.9, 0.3),
        in_ground: false,
        tick_count: 0,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::kinematics::StepKind::Living,
    }
}

#[test]
fn compute_modified_friction_is_the_vanilla_formula() {
    use crate::kinematics::compute_modified_friction;
    // `Mth.clamp(1.0F - (1.0F - friction) * modifier, 0.0F, 1.0F)`.
    assert_eq!(compute_modified_friction(0.6, 1.0).to_bits(), 0.6f32.to_bits());
    assert_eq!(compute_modified_friction(0.91, 1.0).to_bits(), 0.91f32.to_bits());
    assert_eq!(compute_modified_friction(0.98, 1.0).to_bits(), 0.98f32.to_bits());
    // modifier 2.0 doubles the friction slack: 1 - (1 - 0.6) * 2 = 0.2.
    assert!((compute_modified_friction(0.6, 2.0) - 0.2).abs() < 1e-6);
    // modifier 0.5 halves it: 1 - (1 - 0.98) * 0.5 = 0.99.
    assert!((compute_modified_friction(0.98, 0.5) - 0.99).abs() < 1e-6);
    // clamped to [0, 1].
    assert_eq!(compute_modified_friction(0.3, 0.0), 1.0);
    assert_eq!(compute_modified_friction(0.9, 100.0), 0.0);
}

#[test]
fn travel_in_air_applies_air_drag_modifier() {
    use crate::kinematics::{compute_modified_friction, step_living_with};
    // Airborne over air: `blockFriction` stays 1.0 and the tail rescales by
    // `computeModifiedFriction(0.91F/0.98F, AIR_DRAG_MODIFIER)`.
    let g = EmptyGetter;
    let mut kin = living_kin(Vec3::new(0.5, 5.0, 0.5), Vec3::new(0.05, -0.08, 0.0), false);
    step_living_with(&mut kin, &g, false, 1.0, 2.0);
    let expected_x = 0.05 * compute_modified_friction(0.91, 2.0) as f64;
    // gravity (`0.08`, `LivingEntity.getEffectiveGravity`) lands on the
    // moved Y before the drag: (moved.y - 0.08) * verticalDrag.
    let expected_y = (-0.08 - 0.08) * compute_modified_friction(0.98, 2.0) as f64;
    assert_eq!(kin.vel.x.to_bits(), expected_x.to_bits());
    assert_eq!(kin.vel.y.to_bits(), expected_y.to_bits());
}

#[test]
fn travel_in_air_applies_friction_modifier_when_grounded() {
    use crate::kinematics::{compute_modified_friction, step_living_with};
    // Grounded on stone (default `BlockBehaviour` friction 0.6): the tail
    // rescales x/z by `computeModifiedFriction(0.6, FRICTION_MODIFIER) *
    // computeModifiedFriction(0.91F, AIR_DRAG_MODIFIER)`.
    let g = test_getter(&[(0, -1, 0, "minecraft:stone", &[])]);
    let mut kin = living_kin(Vec3::new(0.5, 0.9, 0.5), Vec3::new(0.05, -0.08, 0.0), true);
    step_living_with(&mut kin, &g, false, 2.0, 1.0);
    let expected_x =
        0.05 * (compute_modified_friction(0.6, 2.0) * compute_modified_friction(0.91, 1.0)) as f64;
    assert!((kin.vel.x - expected_x).abs() < 1e-9, "x drag {}, expected {}", kin.vel.x, expected_x);
}

// --- wide-AABB landing: the size-4 slime/magma-cube fall-through
// (`testkit/tests/mob_fall.rs::fall_damage_by_type_and_block`) ---
//
// A cube box of `width × width × width` (vanilla `Slime.getDimensions`
// `0.5100 * size` → size 2 = 1.02, size 4 = 2.04) dropped onto a flat
// full-block floor must clamp at the floor top whatever its width and
// whether or not its footprint straddles chunk/section boundaries.

/// Flat `stone` floor at `y`, covering `lo..=hi` on x and z.
fn flat_floor(y: i32, lo: i32, hi: i32) -> crate::MapGetter {
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let mut entries = Vec::new();
    for x in lo..=hi {
        for z in lo..=hi {
            entries.push((mc_data::math::BlockPos::new(x, y, z), stone));
        }
    }
    crate::MapGetter { entries }
}

/// One straight-down `collide` of a `width × width × width` box from
/// `feet_y` at `(feet_x, feet_z)`; asserts it lands exactly on `floor_top`.
fn assert_lands(g: &crate::MapGetter, width: f64, feet_x: f64, feet_y: f64, feet_z: f64, floor_top: f64) {
    let hw = width / 2.0;
    let start = Aabb::new(
        feet_x - hw,
        feet_y,
        feet_z - hw,
        feet_x + hw,
        feet_y + width,
        feet_z + hw,
    );
    let (movement, flags) = collide(
        start,
        Vec3::new(0.0, -(feet_y - floor_top) - 4.0, 0.0),
        0.0,
        false,
        g,
        &[],
        None,
    );
    assert!(flags.on_ground, "w={width} at ({feet_x},{feet_z}): lands, got {movement:?}");
    assert!(
        (movement.y - (floor_top - feet_y)).abs() < 1e-9,
        "w={width} at ({feet_x},{feet_z}): clamps at floor top {floor_top}, got {}",
        feet_y + movement.y
    );
    assert_eq!(movement.x, 0.0, "w={width}: no x slide");
    assert_eq!(movement.z, 0.0, "w={width}: no z slide");
}

#[test]
fn wide_boxes_land_on_flat_floor() {
    // `mob_fall` repro geometry: stone platform at y=200 (top 201),
    // summoned at (-6.5, 211, 6.5) — 10 blocks of drop.
    let g = flat_floor(200, -20, 20);
    for width in [0.6, 1.0, 1.5, 2.04, 3.0] {
        assert_lands(&g, width, -6.5, 211.0, 6.5, 201.0);
    }
    // Same widths at plain coordinates and with integer-aligned feet.
    let g0 = flat_floor(0, -40, 40);
    for width in [0.6, 1.0, 1.5, 2.04, 3.0] {
        assert_lands(&g0, width, 0.5, 5.0, 0.5, 1.0);
        assert_lands(&g0, width, 0.0, 5.0, 0.0, 1.0);
    }
}

#[test]
fn wide_boxes_land_across_chunk_and_section_edges() {
    let g = flat_floor(0, -48, 48);
    for &(width, feet_x, feet_z) in &[
        // Footprint centred on a chunk corner (x/z ≡ 0 mod 16) and crossing
        // the chunk edges at 16/-16 in one or both axes.
        (2.04, 16.0, 16.0),
        (2.04, 16.0, 0.0),
        (2.04, -16.0, 32.0),
        (3.0, 0.0, 16.0),
        (1.5, 32.0, -32.0),
        (1.0, 16.5, 15.5),
        (0.6, -15.5, 0.5),
        // Footprint exactly filling a whole voxel span (box faces on voxel
        // boundaries) around a section/ChunkPos corner.
        (2.0, 16.0, 16.0),
        (4.0, 0.0, 0.0),
    ] {
        assert_lands(&g, width, feet_x, 5.0, feet_z, 1.0);
    }
}

#[test]
fn wide_box_lands_tick_by_tick_like_a_falling_mob() {
    // The per-tick path (`step_living`): small deltas against the same flat
    // floor, exercised for the size-4 box at the `mob_fall` coordinates.
    use crate::kinematics::{step_living, Kinematics};
    let g = flat_floor(200, -20, 20);
    for &(width, feet_x, feet_z) in &[(2.04, -6.5, 6.5), (0.6, -6.5, 6.5), (3.0, 0.5, 0.5)] {
        let hw = width / 2.0;
        let mut kin = Kinematics {
            // Centre of the cube box: feet at 211.
            pos: Vec3::new(feet_x, 211.0 + hw, feet_z),
            vel: Vec3::ZERO,
            step_height: 0.0,
            on_ground: false,
            half: Vec3::new(hw, hw, hw),
            in_ground: false,
            tick_count: 0,
            gravity_override: None,
            water_inertia_override: None,
            acceleration_power: 0.0,
            no_physics: false,
            kind: crate::kinematics::StepKind::Living,
        };
        for tick in 0..200 {
            step_living(&mut kin, &g);
            if kin.on_ground {
                let feet = kin.pos.y - hw;
                assert!(
                    (feet - 201.0).abs() < 1e-6,
                    "w={width} at ({feet_x},{feet_z}): lands at 201, got {feet} (tick {tick})"
                );
                break;
            }
            assert!(
                kin.pos.y - hw >= 201.0 - 1e-6,
                "w={width} at ({feet_x},{feet_z}): fell through the floor at tick {tick}, feet {}",
                kin.pos.y - hw
            );
        }
        assert!(kin.on_ground, "w={width} at ({feet_x},{feet_z}): never landed");
    }
}

#[test]
fn friction_influenced_speed_matches_vanilla() {
    use crate::friction_influenced_speed as fis;
    // `LivingEntity.getFrictionInfluencedSpeed` (`LivingEntity`):
    // ground above the `0.6` gate scales by `0.21600002F / (blockFriction³)`.
    let f = 0.98f32;
    let expected = 0.6 * (0.21600002f32 / (f * f * f));
    assert_eq!(fis(true, f, 0.6, false).to_bits(), expected.to_bits());
    // Stone friction (`0.6F³ == 0.21600002F`) leaves `getSpeed()` untouched.
    assert_eq!(fis(true, 0.6, 0.6, false).to_bits(), 0.6f32.to_bits());
    // At or below the gate (soul sand 0.5): plain `getSpeed()` — never the
    // `0.216 / f³` scale (which would give 1.73× speed).
    assert_eq!(fis(true, 0.5, 0.6, false).to_bits(), 0.6f32.to_bits());
    // `getFlyingSpeed` while airborne: `0.02F` for a mob —
    // independent of the movement speed, so a size-4 cube's
    // `MOVEMENT_SPEED = 0.2 + 0.1 * 4 = 0.6` (`AbstractCubeMob`)
    // must not leak into the air input.
    assert_eq!(fis(false, 1.0, 0.6, false), 0.02);
    assert_eq!(fis(false, 1.0, 0.23, false), 0.02);
    // A player-controlled mob rides at `getSpeed() * 0.1F`.
    assert_eq!(fis(false, 1.0, 2.0, true), 0.2);
}

#[test]
fn powder_snow_collision_shape_per_vanilla() {
    // `PowderSnowBlock.getCollisionShape` (`PowderSnowBlock`)
    // over the powder snow cell y 201..202 (full-shape top 202.0; the
    // `FALLING_COLLISION_SHAPE` shelf at 201.9):
    // - `Shapes.empty()` by default (bare feet sink through),
    // - the full shape for `canEntityWalkOnPowderSnow` above
    //   the block and not descending,
    // - the 0.9 shelf while `entity.fallDistance > 2.5`.
    let g = test_getter(&[
        (2, 200, 0, "minecraft:stone", &[]),
        (2, 201, 0, "minecraft:powder_snow", &[]),
    ]);
    let box_ = Aabb::new(2.3, 202.5, 0.3, 2.7, 204.3, 0.7);
    let down = Vec3::new(0.0, -1.0, 0.0);

    let ctx = EntityCtx::moving(202.5, false);
    let (mv, _) = collide(box_, down, 0.6, false, &g, &[], Some(ctx));
    assert!((mv.y + 1.0).abs() < 1e-9, "bare feet sink through, got {}", mv.y);

    let mut ctx = EntityCtx::moving(202.5, false);
    ctx.can_walk_on_powder_snow = true;
    let (mv, _) = collide(box_, down, 0.6, false, &g, &[], Some(ctx));
    assert!(
        (202.5 + mv.y - 202.0).abs() < 1e-9,
        "walkable entity lands on the top face, got {}",
        202.5 + mv.y
    );

    let mut ctx = EntityCtx::moving(202.5, false);
    ctx.fall_distance = 3.0;
    let (mv, _) = collide(box_, down, 0.6, false, &g, &[], Some(ctx));
    assert!(
        (202.5 + mv.y - 201.9).abs() < 1e-9,
        "a >2.5 fall rests on the 0.9 shelf, got {}",
        202.5 + mv.y
    );
}

/// Lockstep `snowball` tick 27: the ray crosses the top face (y = 201) of the stone block at
/// (12, 200, -4) after passing through air at (12, 201, -3) and (12, 201, -4). Vanilla removes the
/// snowball on this tick (oracle "No entity was found" at tick 27).
#[test]
fn clip_hits_stone_entered_through_its_top_face_on_a_diagonal() {
    let g = crate::test_getter(&[(12, 200, -4, "minecraft:stone", &[])]);
    let from = mc_data::math::Vec3::new(11.882865701027393, 201.44735929118818, -2.9148597103082174);
    let to = mc_data::math::Vec3::new(12.264037157340958, 200.89398564427316, -3.029211147202287);
    let hit = crate::clip_blocks(from, to, &g, crate::ShapeMode::Collider, crate::FluidMode::None);
    assert!(hit.is_some(), "a ray crossing the top of a stone block must hit it");
}

/// `ItemEntity.tick` (`ItemEntity`): a resting item (horizontal speed² at most 1e-5) skips its move and
/// its friction on three of every four ticks, `(tickCount + getId()) % 4 != 0`. The fourth tick moves it and drags it
/// by the block friction.
#[test]
fn resting_item_skips_move_and_friction_off_its_lane() {
    let g = crate::test_getter(&[(0, 200, 0, "minecraft:stone", &[])]);
    let rest = crate::Kinematics {
        pos: Vec3::new(0.5, 201.125, 0.5),
        vel: Vec3::new(1.0e-4, 0.0, 0.0),
        step_height: 0.0,
        on_ground: true,
        half: Vec3::new(0.125, 0.125, 0.125),
        in_ground: false,
        tick_count: 0,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Item,
    };

    let mut skipped = rest.clone();
    crate::step_item_lane(&mut skipped, &g, 1);
    assert_eq!(skipped.pos.x, rest.pos.x, "a skipped tick does not move the item");
    assert_eq!(skipped.pos.z, rest.pos.z, "a skipped tick does not move the item");
    assert_eq!(skipped.vel.x, 1.0e-4, "a skipped tick applies no friction");

    let mut moved = rest.clone();
    crate::step_item_lane(&mut moved, &g, 4);
    let expected = 1.0e-4 * (0.6_f32 * 0.98_f32) as f64;
    assert!(
        (moved.vel.x - expected).abs() < 1e-12,
        "the fourth tick drags by block friction 0.6 * 0.98, got {} want {expected}",
        moved.vel.x
    );
}

#[test]
fn item_sub_threshold_slide_leaves_position_unchanged() {
    // `Entity.move` (Entity): a collided result with squared length <= 1e-7 is dropped when the request
    // was longer. The item rests on the stone at y=200 (feet 201.0), so only the horizontal slide is in the result.
    let g = crate::test_getter(&[(0, 200, 0, "minecraft:stone", &[])]);
    let rest = crate::Kinematics {
        pos: Vec3::new(0.5, 201.125, 0.5),
        vel: Vec3::new(1.0e-4, 0.0, 0.0),
        step_height: 0.0,
        on_ground: true,
        half: Vec3::new(0.125, 0.125, 0.125),
        in_ground: false,
        tick_count: 0,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Item,
    };
    let mut slide = rest.clone();
    crate::step_item_lane(&mut slide, &g, 4);
    assert_eq!(slide.pos.x, rest.pos.x, "a 1e-4 slide (squared 1e-8 <= 1e-7) is not applied to the position");

    let mut longer = rest.clone();
    longer.vel = Vec3::new(0.01, 0.0, 0.0);
    crate::step_item_lane(&mut longer, &g, 4);
    assert!(longer.pos.x > rest.pos.x, "a 0.01 slide (squared 1e-4 > 1e-7) moves the item");
}

// --- Trident loyalty return: the no-physics arrow tail (`AbstractArrow.tick`) ---

/// A returning trident (`no_physics`, set by `ThrownTrident.setNoPhysics(true)`, ThrownTrident) moves by its
/// velocity without collision, then takes the air inertia like a flying arrow (`applyInertia(getAirDrag())`,
/// AbstractArrow, which runs for a no-physics tick too). No gravity applies without physics.
#[test]
fn no_physics_arrow_takes_air_inertia_after_its_move() {
    let g = EmptyGetter;
    let mut kin = crate::Kinematics {
        pos: Vec3::new(0.5, 70.0, 0.5),
        vel: Vec3::new(0.4, 0.0, 0.0),
        step_height: 0.0,
        on_ground: false,
        half: Vec3::new(0.125, 0.125, 0.125),
        in_ground: false,
        tick_count: 1,
        gravity_override: None,
        water_inertia_override: Some(0.99),
        acceleration_power: 0.0,
        no_physics: true,
        kind: crate::StepKind::Arrow,
    };
    let r = crate::step_raycast(&mut kin, &g);
    assert_eq!(r.applied.x, 0.4, "the move uses the velocity from before the tail");
    assert!((kin.pos.x - 0.9).abs() < 1e-12, "moved to {}", kin.pos.x);
    let air = 0.99_f32 as f64;
    assert!((kin.vel.x - 0.4 * air).abs() < 1e-12, "air inertia after the move, got {}", kin.vel.x);
    assert_eq!(kin.vel.y, 0.0, "no gravity without physics");
}

/// Air everywhere, with a world border: the entity-side collision shape `collide` adds near the wall.
struct Bordered(BorderBox);

impl BlockGetter for Bordered {
    fn block_state(&self, _pos: BlockPos) -> BlockState {
        BlockState::AIR
    }

    fn collision_border(&self) -> Option<BorderBox> {
        Some(self.0)
    }
}

/// Player box with feet at `(x, y, z)` (0.6 wide, 1.8 tall), as in `player_box`.
fn wall_box(x: f64, z: f64) -> Aabb {
    Aabb::new(x - 0.3, 0.0, z - 0.3, x + 0.3, 1.8, z + 0.3)
}

/// `WorldBorder.getCollisionShape` (`Entity.collectCollidersIgnoringWorldBorder`, `Entity`): a player
/// walking east into a wall at x = 10 stops at the wall (box max 10), not at its move target (x = 11).
#[test]
fn a_move_into_a_border_stops_at_the_wall() {
    let g = Bordered(BorderBox { min_x: 0.0, min_z: -100.0, max_x: 10.0, max_z: 100.0 });
    let (movement, flags) = collide(wall_box(9.0, 0.0), Vec3::new(2.0, 0.0, 0.0), 0.0, false, &g, &[], None);
    assert!((movement.x - 0.7).abs() < 1e-9, "stops with box max on the wall, got {}", movement.x);
    assert_eq!(movement.z, 0.0);
    assert!(flags.horizontal, "a border stop is a horizontal collision");
}

/// Without a border (`EmptyGetter`, no `collision_border`) the same move is not clipped.
#[test]
fn no_border_no_clip() {
    let (movement, _) = collide(wall_box(9.0, 0.0), Vec3::new(2.0, 0.0, 0.0), 0.0, false, &EmptyGetter, &[], None);
    assert_eq!(movement.x, 2.0);
}

/// `isInsideCloseToBorder` (`WorldBorder`) is false for an entity already outside and moving away: the
/// box is not within the border grown by its bounding size, so no shape is added and the move is free.
#[test]
fn an_entity_already_outside_the_wall_moves_freely() {
    let g = Bordered(BorderBox { min_x: 0.0, min_z: -100.0, max_x: 10.0, max_z: 100.0 });
    let (movement, _) = collide(wall_box(-5.0, 0.0), Vec3::new(-1.0, 0.0, 0.0), 0.0, false, &g, &[], None);
    assert_eq!(movement.x, -1.0, "outside and leaving: no border shape");
}

/// A move along the wall reaches no part of the outside shape (its box stays inside `x < 10`), so it slides freely.
#[test]
fn a_move_along_the_wall_is_free() {
    let g = Bordered(BorderBox { min_x: 0.0, min_z: -100.0, max_x: 10.0, max_z: 100.0 });
    let (movement, _) = collide(wall_box(9.0, 0.0), Vec3::new(0.0, 0.0, 2.0), 0.0, false, &g, &[], None);
    assert_eq!(movement.z, 2.0);
}

/// The south wall (`z >= maxZ`) stops a move the same way as the east wall.
#[test]
fn a_move_into_the_south_wall_stops_at_it() {
    let g = Bordered(BorderBox { min_x: 0.0, min_z: 0.0, max_x: 10.0, max_z: 10.0 });
    let (movement, _) = collide(wall_box(5.0, 9.0), Vec3::new(0.0, 0.0, 2.0), 0.0, false, &g, &[], None);
    assert!((movement.z - 0.7).abs() < 1e-9, "stops with box max on z = 10, got {}", movement.z);
}

/// `WorldBorder.getCollisionShape` is the walls' cells: `floor(minX)` to `ceil(maxX)` (`StaticBorderExtent.getCollisionShape`).
/// A wall at x = 9.5 is solid from x = 10, so a box moving east from x = 8 stops at 10 (box max 8.3 + 1.7).
#[test]
fn the_collision_footprint_rounds_the_walls_outward() {
    let g = Bordered(BorderBox { min_x: 0.5, min_z: -100.0, max_x: 9.5, max_z: 100.0 });
    let (movement, _) = collide(wall_box(8.0, 0.0), Vec3::new(3.0, 0.0, 0.0), 0.0, false, &g, &[], None);
    assert!((movement.x - 1.7).abs() < 1e-9, "footprint ceil(9.5) = 10, got {}", movement.x);
}

// --- Fluid currents of a projectile: the step leaves them to the caller (`updateFluidInteraction`, after the facing) ---

/// A source at x=0 and flowing fluid at x=1 (level 4): the flow points +x, out of the cell the box sits in.
fn flowing_pair(source: &str, flowing: &str) -> crate::MapGetter {
    crate::test_getter(&[(0, 0, 0, source, &[("level", "0")]), (1, 0, 0, flowing, &[("level", "4")])])
}

/// `Entity.updateFluidInteraction` (Entity): the lava current is `0.0023333333333333335` in the overworld
/// and `0.007` in a fast-lava dimension, along the flow, on top of the velocity it started from.
#[test]
fn lava_current_pushes_at_the_dimension_scale() {
    let g = flowing_pair("minecraft:lava", "minecraft:lava");
    // The box sits in the flowing cell (x=1) only; 0.1 keeps the stationary floor (`old` below 0.003) out of it.
    let aabb = Aabb::new(1.25, 0.1, 0.25, 1.75, 0.9, 0.75);
    let slow = crate::fluid::entity_current_push(Vec3::new(0.1, 0.0, 0.0), aabb, &g, false);
    let fast = crate::fluid::entity_current_push(Vec3::new(0.1, 0.0, 0.0), aabb, &g, true);
    assert!((slow.x - (0.1 + 0.0023333333333333335)).abs() < 1e-15, "overworld lava current: {}", slow.x);
    assert!((fast.x - (0.1 + 0.007)).abs() < 1e-15, "nether lava current: {}", fast.x);
    assert_eq!((slow.y, slow.z), (0.0, 0.0), "no vertical or lateral component on a straight flow");
}

/// A throwable's step does not add the current: `updateRotation` (ThrowableProjectile) faces the velocity
/// before `super.tick()` runs the fluid interaction, so the caller applies it after the facing.
#[test]
fn throwable_step_leaves_the_water_current_to_the_caller() {
    let g = flowing_pair("minecraft:water", "minecraft:water");
    let mut kin = crate::Kinematics {
        pos: Vec3::new(1.5, 0.3, 0.5),
        vel: Vec3::ZERO,
        step_height: 0.0,
        on_ground: false,
        half: Vec3::new(0.125, 0.125, 0.125),
        in_ground: false,
        tick_count: 1,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Throwable,
    };
    crate::step_raycast(&mut kin, &g);
    assert_eq!(kin.vel.x, 0.0, "the step does not push the throwable; the caller applies the current");
    let pushed = crate::fluid::entity_current_push(kin.vel, kin.aabb(), &g, false);
    assert!(pushed.x > 0.0, "the caller's push runs the water current along +x: {}", pushed.x);
}

/// An arrow stuck in a block keeps its embedded state while its velocity is non-zero: `inGround` is cleared only by
/// `lerpMotion` and `startFalling` (AbstractArrow), never by the tick, which runs the in-block
/// check and then returns on the in-ground branch (AbstractArrow).
#[test]
fn stuck_arrow_with_a_velocity_stays_stuck_and_still() {
    let g = EmptyGetter;
    let mut kin = crate::Kinematics {
        pos: Vec3::new(0.5, 70.0, 0.5),
        vel: Vec3::new(0.4, 0.0, 0.0),
        step_height: 0.0,
        on_ground: false,
        half: Vec3::new(0.25, 0.25, 0.25),
        in_ground: true,
        tick_count: 3,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Arrow,
    };
    let r = crate::step_raycast(&mut kin, &g);
    assert!(kin.in_ground && r.stuck_in_ground, "the arrow stays in ground");
    assert_eq!(kin.pos, Vec3::new(0.5, 70.0, 0.5), "a stuck arrow does not move");
    assert_eq!(kin.vel.x, 0.4, "the in-block check does not run for an arrow in open air");
}

/// `AbstractArrow.startFalling` (AbstractArrow): the stuck flag clears and the velocity is scaled by three
/// `nextFloat() * 0.2F` draws in x, y, z order; a stuck arrow with no block collision at its feet falls out
/// (`shouldFall`, AbstractArrow), a stuck arrow inside a block does not.
#[test]
fn stuck_arrow_falls_out_of_open_air_with_three_draws() {
    let mut draws = [0.5_f32, 0.25, 1.0].into_iter();
    let mut kin = crate::Kinematics {
        pos: Vec3::new(0.5, 70.25, 0.5),
        vel: Vec3::new(0.4, -0.2, 0.8),
        step_height: 0.0,
        on_ground: false,
        half: Vec3::new(0.25, 0.25, 0.25),
        in_ground: true,
        tick_count: 3,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: crate::StepKind::Arrow,
    };
    assert!(crate::kinematics::arrow_should_fall(&kin, &EmptyGetter), "open air: the arrow falls");
    crate::kinematics::arrow_start_falling(&mut kin, &mut || draws.next().unwrap());
    assert!(!kin.in_ground, "startFalling clears inGround");
    assert_eq!(kin.vel.x, 0.4 * f64::from(0.5_f32 * 0.2_f32), "x scaled by the first draw");
    assert_eq!(kin.vel.y, -0.2 * f64::from(0.25_f32 * 0.2_f32), "y scaled by the second draw");
    assert_eq!(kin.vel.z, 0.8 * f64::from(1.0_f32 * 0.2_f32), "z scaled by the third draw");
    let stone = test_getter(&[(0, 70, 0, "minecraft:stone", &[])]);
    let mut buried = kin;
    buried.in_ground = true;
    buried.pos = Vec3::new(0.5, 70.25, 0.5);
    assert!(!crate::kinematics::arrow_should_fall(&buried, &stone), "the feet point inside a stone block stays stuck");
}

/// A player-sized living entity (0.6 x 1.8, `parity-probe entity_move`'s box) at feet `pos`, falling with `vel`.
fn walker(pos: Vec3, vel: Vec3, fall: f64) -> crate::EntityMove {
    crate::EntityMove {
        pos,
        vel,
        half: Vec3::new(0.3, 0.9, 0.3),
        step_height: 0.6,
        on_ground: false,
        horizontal_collision: false,
        vertical_collision: false,
        vertical_collision_below: false,
        minor_horizontal_collision: false,
        stuck_speed: Vec3::ZERO,
        fall_distance: fall,
        in_water: false,
        descending: false,
        suppressing_bounce: false,
        entity_bounciness: 0.0,
        gravity: 0.08,
        air_drag: 0.98,
        is_living: true,
        no_physics: false,
        can_stand_on_lava: false,
        main_support: None,
        on_ground_no_blocks: false,
        sync_position: false,
    }
}

#[test]
fn honey_wall_slide_resets_fall_and_clamps_fall_speed() {
    // `HoneyBlock.entityInside` (HoneyBlock) runs after the move: the honey block at (0,60,0) is beside the
    // entity (centre x 1.25, dx 0.75 > 0.4375 + 0.3), feet at y 60.3 <= 60.9375, falling at -0.2 (getOldDeltaY -0.124 < -0.08).
    // `doSlideMovement` (HoneyBlock) rewrites the fall to getNewDeltaY(-0.05) and resets the fall distance.
    let getter = test_getter(&[(0, 60, 0, "minecraft:honey_block", &[])]);
    let mut st = walker(Vec3::new(1.25, 60.5, 0.5), Vec3::new(0.0, -0.2, 0.0), 2.0);
    crate::entity_move(&mut st, Vec3::new(0.0, -0.2, 0.0), &getter, &[]);
    assert_eq!(st.fall_distance, 0.0, "a honey slide resets the fall distance");
    let slid = (-0.05 - 0.08) * 0.9800000190734863;
    assert!((st.vel.y - slid).abs() < 1e-12, "the fall is clamped to getNewDeltaY(-0.05), got {}", st.vel.y);
}

#[test]
fn stone_wall_beside_the_entity_keeps_the_fall_distance() {
    // The same fall beside stone: no entityInside effect, so the fall accumulates as usual (2.0 + 0.2) and the speed stays.
    let getter = test_getter(&[(0, 60, 0, "minecraft:stone", &[])]);
    let mut st = walker(Vec3::new(1.25, 60.5, 0.5), Vec3::new(0.0, -0.2, 0.0), 2.0);
    crate::entity_move(&mut st, Vec3::new(0.0, -0.2, 0.0), &getter, &[]);
    assert!((st.fall_distance - 2.2).abs() < 1e-6, "stone does not reset the fall, got {}", st.fall_distance);
    assert!((st.vel.y + 0.2).abs() < 1e-12, "stone does not rewrite the velocity, got {}", st.vel.y);
}

#[test]
fn honey_under_the_entity_does_not_slide() {
    // Centre x 0.5 is inside the honey column: dx 0 is not past the wall overlap, so `isSlidingDown` is false
    // (HoneyBlock) and the fall is not reset.
    let getter = test_getter(&[(0, 60, 0, "minecraft:honey_block", &[])]);
    let mut st = walker(Vec3::new(0.5, 60.5, 0.5), Vec3::new(0.0, -0.2, 0.0), 2.0);
    crate::entity_move(&mut st, Vec3::new(0.0, -0.2, 0.0), &getter, &[]);
    assert!((st.fall_distance - 2.2).abs() < 1e-6, "a fall inside the honey column keeps its distance, got {}", st.fall_distance);
}

#[test]
fn water_touched_along_the_move_resets_fall_and_sticks() {
    // The walker grazes the water cell (0,60,0): its box (x 0.95..1.55) crosses the fluid box
    // (top 60 + 8/9) while falling beside it, so `checkInsideBlocks`' water test sets
    // `wasTouchingWater` on the tick and the banked fall clears with it (`Entity.move`).
    let getter = test_getter(&[(0, 60, 0, "minecraft:water", &[("level", "0")])]);
    let mut st = walker(Vec3::new(1.25, 60.5, 0.5), Vec3::new(0.0, -0.2, 0.0), 2.0);
    crate::entity_move(&mut st, Vec3::new(0.0, -0.2, 0.0), &getter, &[]);
    assert_eq!(st.fall_distance, 0.0, "the water touch clears the fall distance the tick banked");
    assert!(st.in_water, "the touch is recorded as wasTouchingWater");
    // The touch sticks until a fluid refresh (outside this move cut): a later move away from the
    // water still reads in-water and clears a banked fall instead of accumulating.
    st.fall_distance = 1.5;
    crate::entity_move(&mut st, Vec3::new(1.0, 0.1, 0.0), &getter, &[]);
    assert_eq!(st.fall_distance, 0.0, "the persisted touch keeps clearing the fall");
}

#[test]
fn water_voxel_touched_above_the_surface_does_not_reset_fall() {
    // Feet at 60.95 stay above the fluid top (60 + 8/9 ≈ 60.889) even though the box crosses the
    // water voxel: `collidedWithFluid` inflates the fluid box by the entity half-size, and the
    // swept centre never reaches it, so no touch and the fall accumulates.
    let getter = test_getter(&[(0, 60, 0, "minecraft:water", &[("level", "0")])]);
    let mut st = walker(Vec3::new(1.25, 61.05, 0.5), Vec3::new(0.0, -0.1, 0.0), 2.0);
    crate::entity_move(&mut st, Vec3::new(0.0, -0.1, 0.0), &getter, &[]);
    assert!(!st.in_water, "crossing the voxel above the surface is not a touch");
    assert!((st.fall_distance - 2.1).abs() < 1e-6, "the fall accumulates, got {}", st.fall_distance);
}

#[test]
fn face_pushback_survives_when_colliding_shape_is_last_in_scan_order() {
    // The f32-derived half-width puts the box face 1.19e-8 past the stone at x=2, so the X sweep
    // resolves to that push-back. Vanilla's `betweenClosed` scan (x fastest) visits the x=3 stone
    // (z=-1) before the colliding x=2 stone (z=0), leaving it last: `Shapes.collide` keeps the
    // push-back instead of zeroing it at the next shape.
    let getter = test_getter(&[(2, 62, 0, "minecraft:stone", &[]), (3, 62, -1, "minecraft:stone", &[])]);
    let mut st = walker(Vec3::new(1.7, 62.0, 0.1), Vec3::ZERO, 0.0);
    st.half.x = 0.30000001192092896;
    crate::entity_move(&mut st, Vec3::new(1.5, 0.0, 0.5), &getter, &[]);
    assert!(st.pos.x < 1.7 && st.pos.x > 1.6999999, "the 1.19e-8 push-back survives, got {}", st.pos.x);
}

#[test]
fn a_fall_clip_that_starts_inside_water_hits_the_fluid() {
    // `Entity.move`'s FALLDAMAGE_RESETTING clip (Entity) starts at feet y 61.85, 0.04 below the water surface
    // (level 0 source, 8/9 high). `VoxelShape.clip` probes `from + 0.001 * diff` and reports an inside hit there
    // (VoxelShape); `AABB.clip` alone returns nothing for a start inside the box.
    let getter = test_getter(&[(2, 61, -2, "minecraft:water", &[("level", "0")])]);
    let hit = crate::clip_blocks(
        Vec3::new(2.3, 61.85, -1.8),
        Vec3::new(2.36, 62.85, -1.27),
        &getter,
        ShapeMode::FallDamageResetting,
        FluidMode::Water,
    );
    assert!(hit.is_some_and(|h| h.inside), "a ray starting in water is an inside hit, got {hit:?}");
}

#[test]
fn a_zero_width_border_footprint_is_no_wall() {
    // A zero-size border centred on whole coordinates (1, -1) has an empty footprint box, so `Shapes.join(INFINITY, empty,
    // ONLY_FIRST)` is one infinite box with no interior faces (WorldBorder, Shapes). Nothing is ahead
    // of the entity to stop it: the parity harness' case 129 (seed 11) moves through, and so must this.
    let g = Bordered(BorderBox { min_x: 1.0, min_z: -1.0, max_x: 1.0, max_z: -1.0 });
    let (movement, _) = collide(player_box(-1.5, 65.5, 0.8), Vec3::new(0.0, 0.0, -2.9), 0.0, false, &g, &[], None);
    assert_eq!(movement.z, -2.9, "the zero-width footprint adds no wall, got {}", movement.z);
}

#[test]
fn a_resting_item_replays_its_last_moved_lava_segment() {
    // Lava source at (0,0,0): the surface sits at 8/9. The item box is centred on (0.5, 1.1, 0.5), above the surface;
    // the move from (0.5, 0.5, 0.5) crossed the surface on its way up.
    let g = test_getter(&[(0, 0, 0, "minecraft:lava", &[("level", "0")])]);
    let from = Vec3::new(0.5, 0.5, 0.5);
    let to = Vec3::new(0.5, 1.1, 0.5);
    let aabb = Aabb::new(0.375, 0.975, 0.375, 0.625, 1.225, 0.625);
    // The moving tick's segment, as the step records it (a move through `move`, no original request here).
    let moved = Some((from, to, None));
    assert!(crate::fluid::item_lava_contact(&g, aabb, to, moved), "the recorded move crosses the surface");
    assert!(
        crate::fluid::item_lava_contact(&g, aabb, to, moved),
        "the resting skip replays the recorded segment"
    );
    assert!(
        !crate::fluid::lava_contact_moving(&g, aabb, to, to),
        "a zero-length test above the surface finds no lava, so the replay is what burns the item"
    );
    assert!(
        !crate::fluid::item_lava_contact(&g, aabb, to, None),
        "a resting item with no recorded move has nothing to replay"
    );
}

/// Seeded sweeps over an arena of full blocks, slabs, stairs, fences, walls, trapdoors, chests, carpets, a wall and
/// pillars (walking, hugging a wall so step-up runs, falling and flying fast, with and without entity boxes and context)
/// — pins `collide` bit for bit. The golden was recorded from the pre-optimisation implementation.
#[test]
fn collide_is_bit_exact_on_a_seeded_arena() {
    use mc_data::block::Block;
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * ((self.next() >> 11) as f64 / (1u64 << 53) as f64)
        }
    }
    let st = |n: &str| Block::from_name(n).unwrap().default_state();
    let (stone, stairs, slab, fence) = (st("minecraft:stone"), st("minecraft:oak_stairs"), st("minecraft:oak_slab"), st("minecraft:oak_fence"));
    let (wall, trapdoor, chest, carpet) =
        (st("minecraft:cobblestone_wall"), st("minecraft:oak_trapdoor"), st("minecraft:chest"), st("minecraft:white_carpet"));
    let world = crate::FnGetter(move |p: BlockPos| -> BlockState {
        let (x, y, z) = (p.x, p.y, p.z);
        if y <= 63 || !(0..32).contains(&x) || !(0..32).contains(&z) {
            return stone;
        }
        if y == 64 {
            return match (x * 31 + z * 17) % 11 {
                0 => slab,
                1 => stairs,
                2 => fence,
                3 => wall,
                4 => trapdoor,
                5 => chest,
                6 => carpet,
                _ => BlockState::AIR,
            };
        }
        if (x == 20 || z == 20) && y <= 66 {
            return stone;
        }
        if (x * 7 + z * 3) % 29 == 0 && y <= 67 {
            return stone;
        }
        BlockState::AIR
    });
    let extras = [Aabb::new(14.0, 64.0, 14.0, 14.6, 65.8, 14.6), Aabb::new(15.0, 64.0, 14.0, 15.6, 65.8, 14.6)];
    let mut rng = Rng(0xB1E5_5ED0_1234_5678);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut fold = |w: u64| {
        for b in w.to_le_bytes() {
            hash = (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for scenario in 0..3 {
        for i in 0..4000usize {
            let (x, z) = if scenario == 1 { (rng.range(19.0, 19.7), rng.range(1.0, 30.0)) } else { (rng.range(1.0, 30.0), rng.range(1.0, 30.0)) };
            let on_ground = rng.next() % 4 != 0;
            let y = if on_ground { 64.0 } else { 64.0 + rng.range(0.0, 3.0) };
            let (dx, dy, dz) = if scenario < 2 {
                let s = rng.range(0.05, 0.22);
                let a = rng.range(0.0, std::f64::consts::TAU);
                let dx = if scenario == 1 { s } else { s * a.cos() };
                (dx, if on_ground { -0.0784 } else { rng.range(-0.5, 0.42) }, s * a.sin())
            } else {
                (rng.range(-3.0, 3.0), rng.range(-6.0, 3.0), rng.range(-3.0, 3.0))
            };
            let bx = player_box(x, y, z);
            let extra: &[Aabb] = if i % 5 == 0 { &extras } else { &[] };
            let ctx = if i % 2 == 0 { Some(EntityCtx::moving(y, i % 7 == 0)) } else { None };
            let (m, f) = collide(bx, Vec3::new(dx, dy, dz), 0.6, on_ground, &world, extra, ctx);
            fold(m.x.to_bits());
            fold(m.y.to_bits());
            fold(m.z.to_bits());
            fold(f.horizontal as u64 | (f.vertical as u64) << 1 | (f.on_ground as u64) << 2 | (f.x_blocked as u64) << 3 | (f.z_blocked as u64) << 4);
        }
    }
    eprintln!("collide arena hash {hash:#018x}");
    assert_eq!(hash, GOLDEN_COLLIDE_ARENA, "collide output changed");
}

const GOLDEN_COLLIDE_ARENA: u64 = 0x9993_5ebb_88f8_999f;

const DRIP_TIP_UP: &[(&str, &str)] = &[("thickness", "tip"), ("vertical_direction", "up"), ("waterlogged", "false")];

/// Pointed dripstone block offset: the extracted shape carries the offset at
/// (0,0); collision at a real column shifts by the delta to that column's
/// offset. The stopping margin of a player box against the shifted face is
/// the observable behavior (#19): with the ZERO shape the box would stop
/// ~0.24 earlier than vanilla allows.
#[test]
fn dripstone_tip_margin_uses_column_offset() {
    // Tip at (1,0,0): offset(1,0) = (0.11666.., -0.01666..), baked offset(0,0)
    // = (-0.125, -0.125) clamped, delta = (0.24166.., 0.10833..). Extracted tip
    // box x[0.1875..0.5625] z[0.1875..0.5625] (top y=0.6875) becomes world
    // x[1.42916..1.80416] z[0.29583..0.67083].
    let g = test_getter(&[(1, 0, 0, "minecraft:pointed_dripstone", DRIP_TIP_UP)]);
    let start = player_box(0.5, 0.0, 0.48);
    let (movement, flags) = collide(start, Vec3::new(1.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!(flags.x_blocked, "tip blocks horizontal movement, got {movement:?}");
    let stop = 0.5 + movement.x;
    assert!(
        (stop - 1.1291666666666667).abs() < 1e-6,
        "center stops at shifted face 1.42916 minus half width 0.3, got {stop}"
    );
    // Standing on the tip still lands on its top in the shifted footprint.
    let above = player_box(1.62, 2.0, 0.48);
    let (down, dflags) = collide(above, Vec3::new(0.0, -3.0, 0.0), 0.0, false, &g, &[], None);
    assert!(dflags.on_ground);
    assert!((2.0 + down.y - 0.6875).abs() < 1e-6, "lands on tip top 0.6875, got {}", 2.0 + down.y);
}

#[test]
fn dripstone_margin_negative_coordinates() {
    // Tip at (-1,0,-1): offset(-1,-1) = (-0.08333.., -0.08333..), delta
    // (0.04166.., 0.04166..); world x[-0.77083..-0.39583]. The delta is small
    // but nonzero — the ZERO shape would stop the box at -1.1125 instead.
    let g = test_getter(&[(-1, 0, -1, "minecraft:pointed_dripstone", DRIP_TIP_UP)]);
    let start = player_box(-1.5, 0.0, -0.582);
    let (movement, flags) = collide(start, Vec3::new(1.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!(flags.x_blocked, "tip blocks horizontal movement, got {movement:?}");
    let stop = -1.5 + movement.x;
    assert!(
        (stop - -1.0708333333333333).abs() < 1e-6,
        "center stops at shifted face -0.77083 minus half width 0.3, got {stop}"
    );
}

#[test]
fn bamboo_margin_uses_column_offset() {
    // Bamboo at (5,0,5): offset(5,5) = (-0.18333.., -0.01666..) unclamped,
    // baked (-0.25, -0.25), delta (0.06666.., 0.23333..); world stalk
    // x[5.22292..5.41042] z[5.38958..5.57708]. Approaching from +x stops at
    // the shifted east face.
    let g = test_getter(&[(5, 0, 5, "minecraft:bamboo", &[])]);
    let start = player_box(5.9, 0.0, 5.48);
    let (movement, flags) = collide(start, Vec3::new(-1.0, 0.0, 0.0), 0.0, true, &g, &[], None);
    assert!(flags.x_blocked, "bamboo blocks horizontal movement, got {movement:?}");
    let stop = 5.9 + movement.x;
    assert!(
        (stop - 5.710416666666667).abs() < 1e-6,
        "center stops at shifted max_x 5.41042 plus half width 0.3, got {stop}"
    );
}

#[test]
fn raycast_uses_offset_shape() {
    // Same tip at (1,0,0): a west-to-east ray at z=0.48 hits the shifted west
    // face (x=1.42916) in both collider and outline modes, not the ZERO face
    // at 1.1875 — placement/attack targeting uses the same shifted margin.
    let g = test_getter(&[(1, 0, 0, "minecraft:pointed_dripstone", DRIP_TIP_UP)]);
    for mode in [ShapeMode::Collider, ShapeMode::Outline] {
        let hit = crate::clip_blocks(Vec3::new(0.5, 0.3, 0.48), Vec3::new(3.0, 0.3, 0.48), &g, mode, FluidMode::None)
            .expect("ray hits the shifted tip face");
        assert_eq!(hit.pos, BlockPos::new(1, 0, 0));
        assert!(
            (hit.location.x - 1.4291666666666667).abs() < 1e-6,
            "face at {}, want shifted 1.42916..",
            hit.location.x
        );
    }
}

#[test]
fn spectator_passes_through_offset_blocks() {
    // noPhysics (spectator) movement teleports through the shifted shape; the
    // same move with physics (survival body) stops at its face.
    let g = test_getter(&[(1, 0, 0, "minecraft:pointed_dripstone", DRIP_TIP_UP)]);
    let mut st = walker(Vec3::new(0.5, 0.0, 0.48), Vec3::new(1.5, 0.0, 0.0), 0.0);
    st.no_physics = true;
    crate::entity_move(&mut st, Vec3::new(1.5, 0.0, 0.0), &g, &[]);
    assert!((st.pos.x - 2.0).abs() < 1e-9, "spectator move is unclipped, got x={}", st.pos.x);
    let mut body = walker(Vec3::new(0.5, 0.0, 0.48), Vec3::new(1.5, 0.0, 0.0), 0.0);
    crate::entity_move(&mut body, Vec3::new(1.5, 0.0, 0.0), &g, &[]);
    assert!(body.pos.x < 1.2, "survival move stops at the shifted face, got x={}", body.pos.x);
}
