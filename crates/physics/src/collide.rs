//! Entity-vs-block collision: `Entity.collide` / `collideBoundingBox` /
//! `collideWithShapes` over per-state shapes.
//! (`Entity`,
//! `BlockCollisions`,
//! `Shapes` + `VoxelShape`,
//! `Direction`.)

use std::mem::MaybeUninit;

use mc_data::block::{BlockState, CollisionClass};
use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::{AabbExt, BlockGetter, BorderBox, EPS, STEP_EPS};

/// Outcome flags of [`collide`], mirroring the fields `Entity.move` derives
/// from comparing `delta` against the resolved movement
/// (`horizontalCollision`, `verticalCollision`, `verticalCollisionBelow`,
/// `onGround`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollisionFlags {
    /// `delta.x != movement.x` (`Mth.equal`, 1e-5 tolerance) or same for z.
    pub horizontal: bool,
    /// `delta.y != movement.y`.
    pub vertical: bool,
    /// `vertical && delta.y < 0` — the entity landed this move.
    pub on_ground: bool,
    /// X axis was clipped at all (`movement.x != delta.x`, exact).
    pub x_blocked: bool,
    /// Z axis was clipped at all (exact).
    pub z_blocked: bool,
}
/// Vanilla `Direction.axisStepOrder`: Y first, then the dominant horizontal
/// (`|x| >= |z|` → X then Z, else Z then X).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Y,
    X,
    Z,
}

impl Axis {
    /// `Direction.Axis` order: X, Y, Z.
    fn index(self) -> usize {
        match self {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        }
    }
}

/// Minimal `EntityCollisionContext` for entity movement collision queries
/// (`EntityCollisionContext` + the fields
/// `ScaffoldingBlock.getCollisionShape`/`PowderSnowBlock.getCollisionShape`
/// read). Blocked rays, world-border probes, and item/XP physics pass
/// `None` → vanilla `CollisionContext.empty()`.
#[derive(Clone, Copy, Debug)]
pub struct EntityCtx {
    /// `entity.getY()` — the pre-move entity bottom.
    pub entity_bottom: f64,
    /// `entity.isDescending()` — `isShiftKeyDown`.
    pub descending: bool,
    /// `LivingEntity.canStandOnFluid`-style gate for powder snow:
    /// `PowderSnowBlock.canEntityWalkOnPowderSnow` (leather boots /
    /// `Entity.canWalkOnPowderSnow` override). False for non-living.
    pub can_walk_on_powder_snow: bool,
    /// `entity.fallDistance` (`double`) — powder snow's `> 2.5`
    /// falling-shape gate.
    pub fall_distance: f64,
    /// `LivingEntity.canStandOnFluid(FluidTags.LAVA)` (strider only
    /// — `Strider`) → `LiquidBlock.getCollisionShape`
    /// adds a half-block standing shape on a lava source
    /// (`LiquidBlock`, gated by
    /// `EntityCollisionContext.canStandOnFluid`). False for every
    /// other entity type.
    pub can_stand_on_lava: bool,
}

impl EntityCtx {
    /// `CollisionContext.of(entity)` for a moving player/entity.
    pub fn moving(entity_bottom: f64, descending: bool) -> Self {
        Self {
            entity_bottom,
            descending,
            can_walk_on_powder_snow: false,
            fall_distance: 0.0,
            can_stand_on_lava: false,
        }
    }

    /// `EntityCollisionContext.isAbove(shape, pos, defaultValue)`
    /// : `entityBottom > pos.y + shape.max(Y) - 1e-5`.
    /// `shape_top` = `shape.max(Axis.Y)`; callers pass `f64::MAX` for a full
    /// block (`Shapes.block().max(Y) = 1`) or `0.125` for the 2px bottom
    /// slab (`SHAPE_BELOW_BLOCK`/`SHAPE_UNSTABLE_BOTTOM`).
    fn is_above(&self, shape_top: f64, pos_y: i32) -> bool {
        self.entity_bottom > pos_y as f64 + shape_top - STEP_EPS
    }
}

/// The non-block solids one sweep folds in: entity boxes (`extra`), then the world border's collision shape
/// (`border`, [`border_solids`]). Every axis sweep and every step-up candidate checks both.
#[derive(Clone, Copy)]
struct Solids<'a> {
    extra: &'a [Aabb],
    border: &'a [Aabb],
}

impl<'a> Solids<'a> {
    fn iter(self) -> impl Iterator<Item = &'a Aabb> {
        self.extra.iter().chain(self.border.iter())
    }
}

/// Most block groups / parts a [`BlockCache`] holds; a denser `search` falls back to scanning live per use.
const CACHE_GROUPS: usize = 24;
const CACHE_PARTS: usize = 32;

/// The block collision groups of one `search` box, scanned once ([`for_each_block_group`] order) and replayed for
/// every axis sweep and step-up candidate that shares the box.
/// Uses `MaybeUninit` backing arrays to avoid zeroing ~1.6 KiB on every `collide_dyn` call.
struct BlockCache {
    parts: [MaybeUninit<Aabb>; CACHE_PARTS],
    /// `(first part, part count)` per group, in scan order.
    groups: [MaybeUninit<(u8, u8)>; CACHE_GROUPS],
    n_groups: usize,
    n_parts: usize,
    /// False when the scan overflowed the arrays: the cache is then unusable.
    complete: bool,
}

impl BlockCache {
    fn scan(search: Aabb, getter: &dyn BlockGetter, ctx: Option<EntityCtx>) -> Self {
        let mut c = BlockCache {
            parts: [const { MaybeUninit::uninit() }; CACHE_PARTS],
            groups: [const { MaybeUninit::uninit() }; CACHE_GROUPS],
            n_groups: 0,
            n_parts: 0,
            complete: true,
        };
        for_each_block_group_dyn(search, getter, ctx, &mut |_pos, shape| {
            if c.n_groups == CACHE_GROUPS || c.n_parts + shape.len() > CACHE_PARTS {
                c.complete = false;
                return false;
            }
            for (dst, &src) in c.parts[c.n_parts..c.n_parts + shape.len()]
                .iter_mut()
                .zip(shape)
            {
                dst.write(src);
            }
            c.groups[c.n_groups].write((c.n_parts as u8, shape.len() as u8));
            c.n_groups += 1;
            c.n_parts += shape.len();
            true
        });
        c
    }

    #[inline(always)]
    fn groups_slice(&self) -> &[(u8, u8)] {
        // SAFETY: `groups[0..n_groups]` were initialized in `scan`.
        unsafe { std::slice::from_raw_parts(self.groups.as_ptr().cast(), self.n_groups) }
    }

    #[inline(always)]
    fn parts_slice(&self, start: usize, len: usize) -> &[Aabb] {
        // SAFETY: `parts[start..start+len]` were initialized in `scan`.
        unsafe { std::slice::from_raw_parts(self.parts.as_ptr().add(start).cast(), len) }
    }
}

/// Lazy view of the block shapes meeting `search`. The first query scans the world once; later queries (the other
/// axes of the same sweep, each step-up candidate) replay the cached groups, which holds because the getter, context and
/// box are the same and a sweep never writes the world. The early stop of the live scan only skips getter reads, so
/// replaying all groups yields the same folded distance.
struct BlockScan<'a> {
    search: Aabb,
    getter: &'a dyn BlockGetter,
    ctx: Option<EntityCtx>,
    cache: std::cell::OnceCell<BlockCache>,
}

impl<'a> BlockScan<'a> {
    fn new(search: Aabb, getter: &'a dyn BlockGetter, ctx: Option<EntityCtx>) -> Self {
        Self { search, getter, ctx, cache: std::cell::OnceCell::new() }
    }

    /// [`for_each_block_group`] over `search`; `f` returns `false` to stop.
    #[inline(always)]
    fn for_each_group(&self, mut f: impl FnMut(&[Aabb]) -> bool) {
        let cache = self.cache.get_or_init(|| BlockCache::scan(self.search, self.getter, self.ctx));
        if cache.complete {
            for &(start, len) in cache.groups_slice() {
                if !f(cache.parts_slice(start as usize, len as usize)) {
                    return;
                }
            }
        } else {
            for_each_block_group_dyn(self.search, self.getter, self.ctx, &mut |_pos, shape| f(shape));
        }
    }

    /// [`for_each_block_shape`] over `search`.
    #[inline(always)]
    fn for_each_part(&self, mut f: impl FnMut(Aabb) -> bool) {
        self.for_each_group(|shape| {
            for part in shape {
                if self.search.intersects(part) && !f(*part) {
                    return false;
                }
            }
            true
        });
    }
}

/// `WorldBorder.getCollisionShape()` (`Shapes.join(INFINITY, box, ONLY_FIRST)`, `WorldBorder`) as the eight
/// grid cells around the footprint, full height: the footprint's edges split the outside into a 3x3 grid, and every cell but
/// the middle one is solid. The sweep meets the cell faces the grid has (a north cell still stops an entity at the
/// footprint's west edge), so the cells must not be merged into full-width strips. `Entity.collectCollidersIgnoringWorldBorder`
/// (`Entity`) adds it only when `isInsideCloseToBorder(source, boundingBox)` holds for the swept box, whose
/// sizes are the entity's box plus `|delta|` per axis and whose source is the entity's centre. Away from the wall this is one
/// comparison and no allocation.
fn border_solids(border: BorderBox, entity_box: Aabb, delta: Vec3) -> Option<[Aabb; 8]> {
    let cx = (entity_box.min_x + entity_box.max_x) * 0.5;
    let cz = (entity_box.min_z + entity_box.max_z) * 0.5;
    let x_size = entity_box.max_x - entity_box.min_x + delta.x.abs();
    let z_size = entity_box.max_z - entity_box.min_z + delta.z.abs();
    if !border.is_inside_close_to_border(cx, cz, x_size, z_size) {
        return None;
    }
    let (x0, z0, x1, z1) = border.collision_footprint();
    // A zero-width footprint (a zero-size border on a whole coordinate) makes `Shapes.box` empty (Shapes), so
    // `Shapes.join(INFINITY, empty, ONLY_FIRST)` is one infinite box with no interior faces: nothing ahead to stop the entity.
    if x1 - x0 < 1.0E-7 || z1 - z0 < 1.0E-7 {
        return None;
    }
    let inf = f64::INFINITY;
    let xs = [-inf, x0, x1, inf];
    let zs = [-inf, z0, z1, inf];
    let mut cells = [Aabb::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0); 8];
    let mut n = 0;
    for zi in 0..3 {
        for xi in 0..3 {
            if xi == 1 && zi == 1 {
                continue;
            }
            cells[n] = Aabb::new(xs[xi], -inf, zs[zi], xs[xi + 1], inf, zs[zi + 1]);
            n += 1;
        }
    }
    Some(cells)
}

/// `CollisionGetter.noBorderCollision` (`CollisionGetter`) for a box at rest: whether `entity_box` overlaps the
/// border's collision shape. `borderCollision` gates it with `isInsideCloseToBorder(source, box)`, which [`border_solids`]
/// evaluates with no movement.
#[inline(always)]
pub fn box_hits_border<G: BlockGetter>(entity_box: Aabb, getter: &G) -> bool {
    box_hits_border_dyn(entity_box, getter)
}

/// Non-generic core of [`box_hits_border`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn box_hits_border_dyn(entity_box: Aabb, getter: &dyn BlockGetter) -> bool {
    getter
        .collision_border()
        .and_then(|b| border_solids(b, entity_box, Vec3::ZERO))
        .is_some_and(|shapes| shapes.iter().any(|s| entity_box.intersects(s)))
}

/// Move `entity_box` by `delta`, sliding along block collision shapes.
///
/// * `max_up_step`: `Entity.maxUpStep()` in blocks (`0.0` disables step-up;
///   players are ~`0.6`). `was_on_ground` is the entity's `onGround()` flag
///   *before* this move.
/// * Extra solid boxes (other entities) are passed via `extra` as world-space AABBs; block shapes come from `getter`.
///   The world border's shape comes from `getter.collision_border()`, added only when the entity is close to the wall
///   (`Entity.collectCollidersIgnoringWorldBorder`).
/// * Returns the allowed movement and the collision flags. The caller sets
///   `onGround = vertical && delta.y < 0` and derives horizontal collision
///   from the flags, exactly like `Entity.move`.
///
/// Step-up: tried iff `max_up_step > 0` AND (landed this move OR was already
/// on ground) AND (x or z clipped, exact `!=`). Candidates are gathered from
/// collider Y-coords (see [`step_candidates`]); the first candidate whose
/// horizontal travel strictly beats the slide wins, rebased onto the original
/// box.
#[inline(always)]
pub fn collide<G: BlockGetter>(
    entity_box: Aabb,
    delta: Vec3,
    max_up_step: f32,
    was_on_ground: bool,
    getter: &G,
    extra: &[Aabb],
    ctx: Option<EntityCtx>,
) -> (Vec3, CollisionFlags) {
    collide_dyn(entity_box, delta, max_up_step, was_on_ground, getter, extra, ctx)
}

/// Non-generic core of [`collide`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn collide_dyn(
    entity_box: Aabb,
    delta: Vec3,
    max_up_step: f32,
    was_on_ground: bool,
    getter: &dyn BlockGetter,
    extra: &[Aabb],
    ctx: Option<EntityCtx>,
) -> (Vec3, CollisionFlags) {
    // Fast path for stationary grounded mobs (`delta.x == 0 && delta.z == 0 && delta.y < 0`):
    // if `entity_box.min_y` rests on the top face (`by + 1.0`) of any full-cube block under its
    // footprint, Y travel clamps to 0.0 immediately without allocating/scanning `BlockCache`.
    if delta.x == 0.0
        && delta.z == 0.0
        && delta.y < 0.0
        && delta.y >= -1.0
        && extra.is_empty()
        && entity_box.max_x - entity_box.min_x > EPS * 2.0
        && entity_box.max_z - entity_box.min_z > EPS * 2.0
    {
        let by = (entity_box.min_y - EPS).floor() as i32;
        let top = (by + 1) as f64;
        if entity_box.min_y == top {
            let x0 = (entity_box.min_x + EPS).floor() as i32;
            let x1 = (entity_box.max_x - EPS).floor() as i32;
            let z0 = (entity_box.min_z + EPS).floor() as i32;
            let z1 = (entity_box.max_z - EPS).floor() as i32;
            if x1 - x0 <= 2 && z1 - z0 <= 2 {
                let mut supported = false;
                'support: for bx in x0..=x1 {
                    for bz in z0..=z1 {
                        if getter.block_state(BlockPos::new(bx, by, bz)).physics().collision_class
                            == CollisionClass::FullCube
                        {
                            supported = true;
                            break 'support;
                        }
                    }
                }
                if supported {
                    return (Vec3::ZERO, flags_for(delta, Vec3::ZERO));
                }
            }
        }
    }

    let border_shape = getter.collision_border().and_then(|b| border_solids(b, entity_box, delta));
    let border: &[Aabb] = border_shape.as_ref().map_or(&[], |s| s.as_slice());
    let solids = Solids { extra, border };
    let step = collide_box(entity_box, delta, getter, solids, ctx);
    let x_blocked = delta.x != step.x;
    let y_blocked = delta.y != step.y;
    let z_blocked = delta.z != step.z;
    let landed = y_blocked && delta.y < 0.0;

    if max_up_step > 0.0 && (landed || was_on_ground) && (x_blocked || z_blocked) {
        // Grounded box: the box already displaced by the Y resolution.
        let grounded = if landed {
            entity_box.moved(0.0, step.y, 0.0)
        } else {
            entity_box
        };
        // Step-up search box: expand towards (x, step, z), shrunk by 1e-5
        // from below only when not already grounded.
        let mut search = grounded.expanded_towards(delta.x, max_up_step as f64, delta.z);
        if !landed {
            search = search.expanded_towards(0.0, -STEP_EPS, 0.0);
        }
        let skip = step.y as f32;
        if let Some(stepped) = try_step_up(grounded, entity_box, delta, max_up_step, skip, search, getter, solids, step, ctx) {
            return (stepped, flags_for(delta, stepped));
        }
    }

    (step, flags_for(delta, step))
}

/// The block collision boxes `CollisionGetter.getBlockCollisions` yields over `area`, flattened in its order (each
/// block's shape boxes, blocks scanned as [`for_each_block_shape`] scans them). `ExperienceOrb.unstuckIfPossible`
/// builds its obstacles from these.
#[inline(always)]
pub fn block_collision_boxes<G: BlockGetter>(area: Aabb, getter: &G) -> Vec<Aabb> {
    block_collision_boxes_dyn(area, getter)
}

/// Non-generic core of [`block_collision_boxes`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn block_collision_boxes_dyn(area: Aabb, getter: &dyn BlockGetter) -> Vec<Aabb> {
    let mut out = Vec::new();
    for_each_block_shape(area, getter, None, |b| {
        out.push(b);
        true
    });
    out
}

/// The block shapes `CollisionGetter.getBlockCollisions` yields over `area`: one box list per block, in world space,
/// holding the whole shape of every block whose shape meets `area` (`BlockCollisions` yields whole shapes).
/// `PortalShape.findCollisionFreePosition` filters each shape by its bounds against the world border, so the shapes
/// are kept whole (`CollisionGetter`).
#[inline(always)]
pub fn block_collision_shapes<G: BlockGetter>(area: Aabb, getter: &G) -> Vec<Vec<Aabb>> {
    block_collision_shapes_dyn(area, getter)
}

/// Non-generic core of [`block_collision_shapes`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn block_collision_shapes_dyn(area: Aabb, getter: &dyn BlockGetter) -> Vec<Vec<Aabb>> {
    let mut out = Vec::new();
    for_each_block_group(area, getter, None, |_pos, shape: &[Aabb]| {
        out.push(shape.to_vec());
        true
    });
    out
}

/// Whether `entity_box` intersects any solid collider: the negation of
/// `CollisionGetter.noCollision` (which folds to
/// `!Shapes.joinIsNotEmpty(entityShape, blockShape, AND)` per voxel).
/// Used for `ExperienceOrb`'s stuck check and item `noPhysics` probes.
#[inline(always)]
pub fn box_collides<G: BlockGetter>(entity_box: Aabb, getter: &G, extra: &[Aabb], ctx: Option<EntityCtx>) -> bool {
    box_collides_dyn(entity_box, getter, extra, ctx)
}

/// Non-generic core of [`box_collides`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn box_collides_dyn(entity_box: Aabb, getter: &dyn BlockGetter, extra: &[Aabb], ctx: Option<EntityCtx>) -> bool {
    if extra.iter().any(|b| entity_box.intersects(b)) {
        return true;
    }
    let mut hit = false;
    for_each_block_shape(entity_box, getter, ctx, |_| {
        hit = true;
        false
    });
    hit
}

/// `ServerGamePacketListenerImpl.isEntityCollidingWithAnythingNew`
/// (`ServerGamePacketListenerImpl`,
/// 26.1.2), blocks half: whether any solid shape intersecting `new_box` fails
/// to touch `old_box`. Both boxes are deflated by [`STEP_EPS`] first (the
/// `9.999999747378752E-6` in), so faces that merely touch
/// (feet standing exactly on the floor) don't count as new. Entity shapes
/// fold in via `extra` (same slot [`collide`] uses for non-block colliders).
#[inline(always)]
pub fn collides_with_anything_new<G: BlockGetter>(
    old_box: Aabb,
    new_box: Aabb,
    getter: &G,
    extra: &[Aabb],
    ctx: Option<EntityCtx>,
) -> bool {
    collides_with_anything_new_dyn(old_box, new_box, getter, extra, ctx)
}

/// Non-generic core of [`collides_with_anything_new`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn collides_with_anything_new_dyn(
    old_box: Aabb,
    new_box: Aabb,
    getter: &dyn BlockGetter,
    extra: &[Aabb],
    ctx: Option<EntityCtx>,
) -> bool {
    let shrink = STEP_EPS;
    let old_d = Aabb::new(
        old_box.min_x + shrink,
        old_box.min_y + shrink,
        old_box.min_z + shrink,
        old_box.max_x - shrink,
        old_box.max_y - shrink,
        old_box.max_z - shrink,
    );
    let new_d = Aabb::new(
        new_box.min_x + shrink,
        new_box.min_y + shrink,
        new_box.min_z + shrink,
        new_box.max_x - shrink,
        new_box.max_y - shrink,
        new_box.max_z - shrink,
    );
    if extra.iter().any(|b| new_d.intersects(b) && !old_d.intersects(b)) {
        return true;
    }
    // `CollisionGetter.borderCollision` (`CollisionGetter`): the world border's
    // collision shape joins the block colliders for the new position. The border
    // is one joined shape of the eight cells around the footprint, so a box that
    // already intersected it (outside the border, or touching the wall) is not a
    // new collision — only a box moving into the wall from the inside/free side.
    if let Some(border) = getter.collision_border() {
        let swept = Vec3::new(
            new_box.min_x - old_box.min_x,
            0.0,
            new_box.min_z - old_box.min_z,
        );
        if let Some(cells) = border_solids(border, old_box, swept) {
            let hits_new = cells.iter().any(|cell| new_d.intersects(cell));
            let hits_old = cells.iter().any(|cell| old_d.intersects(cell));
            if hits_new && !hits_old {
                return true;
            }
        }
    }
    let mut found = false;
    // Iterate whole per-block collision shapes (`VoxelShape` groups) over the
    // deflated new box so moving between sub-boxes of the same multi-box block
    // (fences, walls, stairs, panes) is not misclassified as a new collision.
    for_each_block_group(new_d, getter, ctx, |_pos, shape| {
        if !shape.iter().any(|b| old_d.intersects(b)) {
            found = true;
            false
        } else {
            true
        }
    });
    found
}


fn flags_for(delta: Vec3, movement: Vec3) -> CollisionFlags {
    let x_blocked = delta.x != movement.x;
    let z_blocked = delta.z != movement.z;
    let vertical = delta.y != movement.y;
    CollisionFlags {
        horizontal: !mth_equal(delta.x, movement.x) || !mth_equal(delta.z, movement.z),
        vertical,
        on_ground: vertical && delta.y < 0.0,
        x_blocked,
        z_blocked,
    }
}


/// Vanilla `Mth.equal(a, b)`: `|b - a| < (double)1e-5F`.
#[inline]
pub(crate) fn mth_equal(a: f64, b: f64) -> bool {
    (b - a).abs() < 1e-5f32 as f64
}

/// `Entity.collideBoundingBox` without the entity-shape plumbing: sweep the
/// box expanded towards `delta` and resolve per-axis in step order.
///
/// Defensive bound: vanilla never feeds `collide` a huge delta (the move
/// handler rejects NaN/inf claims and moved-too-quickly BEFORE simulating),
/// but a stale-anchor spike that reaches here would expand the block scan
/// over thousands of voxels in one tick (the scan cost is the swept volume).
/// Clamp each axis to ±128 blocks: 200× the per-tick speed budget, so honest
/// moves (and knockback/elytra deltas) pass through untouched while the
/// wedge path stays bounded.
fn collide_box(entity_box: Aabb, delta: Vec3, getter: &dyn BlockGetter, solids: Solids, ctx: Option<EntityCtx>) -> Vec3 {
    if delta.x == 0.0 && delta.y == 0.0 && delta.z == 0.0 {
        return delta;
    }
    let delta = Vec3::new(
        delta.x.clamp(-128.0, 128.0),
        delta.y.clamp(-128.0, 128.0),
        delta.z.clamp(-128.0, 128.0),
    );
    let search = entity_box.expanded_towards_vec(delta);
    collide_with_shapes(entity_box, delta, &BlockScan::new(search, getter, ctx), solids)
}

/// `Entity.collideWithShapes(movement, box, shapes)`: resolve each nonzero
/// axis in [`Axis`] step order against the box already displaced by the
/// previously resolved axes.
fn collide_with_shapes(entity_box: Aabb, delta: Vec3, scan: &BlockScan<'_>, solids: Solids) -> Vec3 {
    let x_first = delta.x.abs() >= delta.z.abs();
    let order: [Axis; 3] = if x_first { [Axis::Y, Axis::X, Axis::Z] } else { [Axis::Y, Axis::Z, Axis::X] };
    let mut resolved = Vec3::ZERO;
    for axis in order {
        let axis_delta = match axis {
            Axis::X => delta.x,
            Axis::Y => delta.y,
            Axis::Z => delta.z,
        };
        if axis_delta != 0.0 {
            let moved_box = entity_box.moved_by(resolved);
            let c = collide_axis(axis, moved_box, scan, solids, axis_delta);
            match axis {
                Axis::X => resolved.x = c,
                Axis::Y => resolved.y = c,
                Axis::Z => resolved.z = c,
            }
        }
    }
    resolved
}


/// `EntityType.getYOffset` (`EntityType`) for a `tryMoveDown` spawn: `Shapes.collide(Y, entityBox, shapes, -1.0)`
/// over the target cell's collisions. The caller adds `1.0` to the cell's floor. Returns the allowed travel, in `[-1, 0]`.
#[inline(always)]
pub fn collide_down_onto_cell<G: BlockGetter>(entity_box: Aabb, cell: Aabb, getter: &G, distance: f64) -> f64 {
    collide_down_onto_cell_dyn(entity_box, cell, getter, distance)
}

/// Non-generic core of [`collide_down_onto_cell`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn collide_down_onto_cell_dyn(entity_box: Aabb, cell: Aabb, getter: &dyn BlockGetter, distance: f64) -> f64 {
    collide_axis(Axis::Y, entity_box, &BlockScan::new(cell, getter, None), Solids { extra: &[], border: &[] }, distance)
}

/// Most boxes one collision shape takes here: a block's parts, the border's cells, or one entity box. Stack arrays
/// are sized from it; a test checks every block state fits.
const VOXEL_MAX_PARTS: usize = 16;
/// Coordinates per axis of a shape of `VOXEL_MAX_PARTS` boxes: two edges each.
const VOXEL_MAX_COORDS: usize = 2 * VOXEL_MAX_PARTS;

/// The coordinate list of one axis of a `VoxelShape` built from some boxes: the edges sorted ascending, with a value
/// within `1e-7` of the previous kept one merged into it (`IndirectMerger`). Stack storage only.
struct AxisCoords<const N: usize> {
    values: [f64; N],
    len: usize,
}

impl<const N: usize> AxisCoords<N> {
    fn of(parts: &[Aabb], ax: usize) -> Self {
        assert!(parts.len() <= VOXEL_MAX_PARTS, "collision shape has {} boxes, max {VOXEL_MAX_PARTS}", parts.len());
        debug_assert!(2 * parts.len() <= N);
        let mut values = [0.0f64; N];
        let mut raw = 0;
        for part in parts {
            let (lo, hi) = span(part, ax);
            values[raw] = lo;
            values[raw + 1] = hi;
            raw += 2;
        }
        values[..raw].sort_unstable_by(f64::total_cmp);
        let mut len = 0;
        for i in 0..raw {
            let v = values[i];
            if len == 0 || v - values[len - 1] > EPS {
                values[len] = v;
                len += 1;
            }
        }
        AxisCoords { values, len }
    }

    fn coords(&self) -> &[f64] {
        &self.values[..self.len]
    }
}

/// The `(min, max)` of `b` on axis index `ax` (0 = X, 1 = Y, 2 = Z).
fn span(b: &Aabb, ax: usize) -> (f64, f64) {
    match ax {
        0 => (b.min_x, b.max_x),
        1 => (b.min_y, b.max_y),
        _ => (b.min_z, b.max_z),
    }
}

/// Whether `b` covers the cell `[lo, hi]` on axis index `ax`.
fn covers(b: &Aabb, ax: usize, (lo, hi): (f64, f64)) -> bool {
    let (min, max) = span(b, ax);
    min <= lo + EPS && hi <= max + EPS
}

/// Sweep one axis: `Shapes.collide` (`Shapes`) folded over every collider, one `VoxelShape` at a time
/// ([`voxel_collide`]): an entity box, the world border's cells together (`WorldBorder.getCollisionShape`), and each
/// block's whole shape (`CollisionGetter.getBlockCollisions` yields whole shapes). Before each shape the remaining travel
/// is checked against `1e-7`; a shorter travel returns `0.0` (`Shapes`), so a 1e-8 push back out of a face
/// survives only when no shape follows it.
fn collide_axis(axis: Axis, moving: Aabb, scan: &BlockScan<'_>, solids: Solids, mut distance: f64) -> f64 {
    // Non-finite travel can never resolve (vanilla rejects NaN/inf claims
    // before simulating) — return it unmoved rather than sweeping NaN.
    if !distance.is_finite() {
        return 0.0;
    }
    for shape in solids.extra {
        if distance.abs() < EPS {
            return 0.0;
        }
        distance = voxel_collide(axis, moving, std::slice::from_ref(shape), distance);
    }
    if !solids.border.is_empty() {
        if distance.abs() < EPS {
            return 0.0;
        }
        distance = voxel_collide(axis, moving, solids.border, distance);
    }
    let mut stopped = false;
    scan.for_each_group(|shape| {
        if distance.abs() < EPS {
            stopped = true;
            return false;
        }
        distance = voxel_collide(axis, moving, shape, distance);
        true
    });
    if stopped { 0.0 } else { distance }
}

/// `VoxelShape.collideX` (`VoxelShape`) for one shape given as world-space boxes. The shape's discrete grid
/// has the coordinate lists of [`AxisCoords`] and a cell is solid when its centre is inside a box. The moving box's
/// `±1e-7` insets pick the cell ranges on the other two axes as `findIndex` does, and the travel is clamped against the
/// first solid cell the box reaches along `axis` (`isFullWide`). Stack arrays only: no allocation per shape.
fn voxel_collide(axis: Axis, moving: Aabb, parts: &[Aabb], distance: f64) -> f64 {
    if parts.is_empty() {
        return distance;
    }
    if distance.abs() < EPS {
        return 0.0;
    }
    // A single box (every full block, slab, carpet…) collapses `VoxelShape`'s 1×1×1 discrete grid to direct
    // bounds checks without sorting or binary-searching stack arrays.
    if let [part] = parts {
        voxel_collide_one(axis, moving, part, distance)
    } else {
        voxel_collide_n::<VOXEL_MAX_COORDS>(axis, moving, parts, distance)
    }
}

/// Closed-form specialization of [`voxel_collide_n`] for a 1-box `VoxelShape` (`parts.len() == 1`).
#[inline]
fn voxel_collide_one(axis: Axis, moving: Aabb, p: &Aabb, mut distance: f64) -> f64 {
    if !(p.max_x - p.min_x > EPS && p.max_y - p.min_y > EPS && p.max_z - p.min_z > EPS) {
        return distance;
    }
    let a = axis.index();
    let b = (a + 1) % 3;
    let c = (a + 2) % 3;
    let (min_b, max_b) = span(&moving, b);
    let (pb_min, pb_max) = span(p, b);
    if min_b + EPS >= pb_max || max_b - EPS < pb_min {
        return distance;
    }
    let (min_c, max_c) = span(&moving, c);
    let (pc_min, pc_max) = span(p, c);
    if min_c + EPS >= pc_max || max_c - EPS < pc_min {
        return distance;
    }
    let (min_a, max_a) = span(&moving, a);
    let (pa_min, pa_max) = span(p, a);
    if distance > 0.0 && max_a - EPS < pa_min {
        let new_distance = pa_min - max_a;
        if new_distance >= -EPS {
            distance = distance.min(new_distance);
        }
    } else if distance < 0.0 && min_a + EPS >= pa_max {
        let new_distance = pa_max - min_a;
        if new_distance <= EPS {
            distance = distance.max(new_distance);
        }
    }
    distance
}

fn voxel_collide_n<const N: usize>(axis: Axis, moving: Aabb, parts: &[Aabb], mut distance: f64) -> f64 {
    let a = axis.index();
    let b = (a + 1) % 3;
    let c = (a + 2) % 3;
    let grid = [AxisCoords::<N>::of(parts, 0), AxisCoords::<N>::of(parts, 1), AxisCoords::<N>::of(parts, 2)];
    let (min_a, max_a) = span(&moving, a);
    let (min_b, max_b) = span(&moving, b);
    let (min_c, max_c) = span(&moving, c);
    // `findIndex`: the last coordinate index at or below `v`, or -1.
    let find = |ax: usize, v: f64| grid[ax].coords().partition_point(|&x| x <= v) as i32 - 1;
    // Cell count per axis: `shape.getSize`.
    let cells = |ax: usize| grid[ax].len as i32 - 1;
    let a_min = find(a, min_a + EPS);
    let a_max = find(a, max_a - EPS);
    let b_min = find(b, min_b + EPS).max(0);
    let b_max = (find(b, max_b - EPS) + 1).min(cells(b));
    let c_min = find(c, min_c + EPS).max(0);
    let c_max = (find(c, max_c - EPS) + 1).min(cells(c));
    // `isFullWide`: a cell is solid when one box covers it. Box edges are coordinates, so covering is exact up to the
    // merge tolerance; the border's infinite cells stay covered (a centre test would miss them).
    let full = |ia: i32, ib: i32, ic: i32| {
        let cell = |ax: usize, i: i32| (grid[ax].coords()[i as usize], grid[ax].coords()[i as usize + 1]);
        let (ca, cb, cc) = (cell(a, ia), cell(b, ib), cell(c, ic));
        parts.iter().any(|p| covers(p, a, ca) && covers(p, b, cb) && covers(p, c, cc))
    };
    let at = |ia: i32| grid[a].coords()[ia as usize];
    if distance > 0.0 {
        for ia in (a_max + 1)..cells(a) {
            for ib in b_min..b_max {
                for ic in c_min..c_max {
                    if full(ia, ib, ic) {
                        let new_distance = at(ia) - max_a;
                        if new_distance >= -EPS {
                            distance = distance.min(new_distance);
                        }
                        return distance;
                    }
                }
            }
        }
    } else if distance < 0.0 {
        for ia in (0..a_min).rev() {
            for ib in b_min..b_max {
                for ic in c_min..c_max {
                    if full(ia, ib, ic) {
                        let new_distance = at(ia + 1) - min_a;
                        if new_distance <= EPS {
                            distance = distance.max(new_distance);
                        }
                        return distance;
                    }
                }
            }
        }
    }
    distance
}

/// Step-up retry. `grounded` is the Y-resolved box, `original` the pre-move
/// box (for the final rebase), `slide` the no-step resolution.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn try_step_up(
    grounded: Aabb,
    original: Aabb,
    delta: Vec3,
    max_up_step: f32,
    skip: f32,
    search: Aabb,
    getter: &dyn BlockGetter,
    solids: Solids,
    slide: Vec3,
    ctx: Option<EntityCtx>,
) -> Option<Vec3> {
    // One block scan of `search` serves the candidate collection and every candidate's axis sweeps.
    let scan = BlockScan::new(search, getter, ctx);
    let slide_h = slide.x * slide.x + slide.z * slide.z;
    // Collect candidate heights: every collider box min/max Y relative to
    // the grounded box, in (0, max_up_step], skipping `slide.y`.
    let mut cands = [0.0f32; 64];
    let mut n = 0usize;
    let mut push = |rel: f32| {
        if rel < 0.0 || rel == skip || rel > max_up_step {
            return;
        }
        if cands[..n].contains(&rel) {
            return;
        }
        if n < cands.len() {
            cands[n] = rel;
            n += 1;
        }
    };
    for shape in solids.iter() {
        push((shape.min_y - grounded.min_y) as f32);
        push((shape.max_y - grounded.min_y) as f32);
    }
    scan.for_each_part(|world_box| {
        push((world_box.min_y - grounded.min_y) as f32);
        push((world_box.max_y - grounded.min_y) as f32);
        true
    });
    // Ascending insertion sort (vanilla `FloatArrays.unstableSort`).
    for i in 1..n {
        let mut j = i;
        while j > 0 && cands[j] < cands[j - 1] {
            cands.swap(j, j - 1);
            j -= 1;
        }
    }
    for &h in &cands[..n] {
        let attempt = Vec3::new(delta.x, h as f64, delta.z);
        let stepped = collide_with_shapes(grounded, attempt, &scan, solids);
        if stepped.x * stepped.x + stepped.z * stepped.z > slide_h {
            // `Entity.collide` returns `stepFromGround.subtract(0, distanceToGround, 0)`
            // with `distanceToGround = aabb.minY - groundedAABB.minY`
            // (`Entity`): the step is measured from the grounded box,
            // and the fall already spent is added back, so the net Y is
            // `stepped.y - (original.min_y - grounded.min_y)`.
            let distance_to_ground = original.min_y - grounded.min_y;
            return Some(Vec3::new(stepped.x, stepped.y - distance_to_ground, stepped.z));
        }
    }
    None
}

/// Blocks the collision scan special-cases, resolved to ids once. A name
/// compare per visited voxel (the old `match block.name()`) cost a memcmp per
/// candidate in the tick profile; `None` (name not registered) never matches,
/// as the string compare never did.
struct SpecialBlocks {
    moving_piston: Option<mc_data::block::Block>,
    scaffolding: Option<mc_data::block::Block>,
    powder_snow: Option<mc_data::block::Block>,
    lava: Option<mc_data::block::Block>,
}

fn special_blocks() -> &'static SpecialBlocks {
    static SPECIAL: std::sync::LazyLock<SpecialBlocks> = std::sync::LazyLock::new(|| SpecialBlocks {
        moving_piston: mc_data::block::Block::from_name("minecraft:moving_piston"),
        scaffolding: mc_data::block::Block::from_name("minecraft:scaffolding"),
        powder_snow: mc_data::block::Block::from_name("minecraft:powder_snow"),
        lava: mc_data::block::Block::from_name("minecraft:lava"),
    });
    &SPECIAL
}

/// `CollisionGetter.findSupportingBlock` (`CollisionGetter`): the
/// block position whose collision shape intersects `search` closest to the
/// entity's centre (`distToCenterSqr`), ties broken by the `Vec3i` order
/// (y, then z, then x). `BlockCollisions` yields block positions, so the
/// border's collision shape is not a candidate — a wall keeps an entity in
/// but never counts as its supporting block.
#[inline(always)]
pub fn find_supporting_block<G: BlockGetter>(search: Aabb, source: Vec3, getter: &G, ctx: Option<EntityCtx>) -> Option<BlockPos> {
    find_supporting_block_dyn(search, source, getter, ctx)
}

/// Non-generic core of [`find_supporting_block`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn find_supporting_block_dyn(search: Aabb, source: Vec3, getter: &dyn BlockGetter, ctx: Option<EntityCtx>) -> Option<BlockPos> {
    let mut best: Option<BlockPos> = None;
    let mut best_dist = f64::MAX;
    for_each_block_shape_pos(search, getter, ctx, |pos, _| {
        // `Vec3i.distToCenterSqr`: distance to the voxel's centre point.
        let dx = pos.x as f64 + 0.5 - source.x;
        let dy = pos.y as f64 + 0.5 - source.y;
        let dz = pos.z as f64 + 0.5 - source.z;
        let dist = dx * dx + dy * dy + dz * dz;
        // `Vec3i.compareTo` (`Vec3i`): y first, then z, then x. A tie replaces the support when
        // `mainSupport.compareTo(pos) < 0` (`CollisionGetter`), so the larger position wins.
        if dist < best_dist || (dist == best_dist && best.map_or(true, |b| (b.y, b.z, b.x) < (pos.y, pos.z, pos.x))) {
            best = Some(pos);
            best_dist = dist;
        }
        true
    });
    best
}

#[inline(always)]
fn for_each_block_shape(search: Aabb, getter: &dyn BlockGetter, ctx: Option<EntityCtx>, mut f: impl FnMut(Aabb) -> bool) {
    for_each_block_shape_pos_dyn(search, getter, ctx, &mut |_pos, b| f(b));
}

/// Per-part view of [`for_each_block_group`], with the voxel each part came from.
#[inline(always)]
fn for_each_block_shape_pos(search: Aabb, getter: &dyn BlockGetter, ctx: Option<EntityCtx>, mut f: impl FnMut(BlockPos, Aabb) -> bool) {
    for_each_block_shape_pos_dyn(search, getter, ctx, &mut f);
}

#[inline(never)]
fn for_each_block_shape_pos_dyn(
    search: Aabb,
    getter: &dyn BlockGetter,
    ctx: Option<EntityCtx>,
    f: &mut dyn FnMut(BlockPos, Aabb) -> bool,
) {
    for_each_block_group_dyn(search, getter, ctx, &mut |pos, shape: &[Aabb]| {
        for part in shape {
            if search.intersects(part) && !f(pos, *part) {
                return false;
            }
        }
        true
    });
}

/// Iterate every solid block collision box intersecting `search`
/// (world-space AABBs), mirroring `BlockCollisions.computeNext`.
///
/// Scan bounds are `floor(min - 1e-7) - 1 ..= floor(max + 1e-7) + 1`
/// (epsilon guards exact integer boundaries; the outer `∓1` is a one-block
/// margin for shapes that extend past their voxel). Corner voxels of the
/// scan cube are skipped; face voxels only keep
/// large-collision-shape blocks; edge voxels skip everything but
/// `minecraft:moving_piston`. Shapes are positioned at their voxel and
/// tested: full-cube shapes via strict box intersection, others via
/// box-vs-shape overlap (equivalent to `Shapes.joinIsNotEmpty(AND)` for
/// AABB-only shapes).
///
/// The closure returns `false` to stop early (used by the per-axis sweep).
#[inline(always)]
fn for_each_block_group(search: Aabb, getter: &dyn BlockGetter, ctx: Option<EntityCtx>, mut f: impl FnMut(BlockPos, &[Aabb]) -> bool) {
    for_each_block_group_dyn(search, getter, ctx, &mut f);
}

#[inline(never)]
fn for_each_block_group_dyn(
    search: Aabb,
    getter: &dyn BlockGetter,
    ctx: Option<EntityCtx>,
    f: &mut dyn FnMut(BlockPos, &[Aabb]) -> bool,
) {
    // Same defensive bound as `collide_box`: the scan cost is the search
    // volume, so a huge search box iterates millions of voxels in one call.
    // Skip the scan past 256 per axis (vanilla collide never searches
    // wider — honest sweeps are <2 blocks; play clamps to ±100 first).
    if search.max_x - search.min_x > 256.0
        || search.max_y - search.min_y > 256.0
        || search.max_z - search.min_z > 256.0
    {
        return;
    }
    let x0 = (search.min_x - EPS).floor() as i32 - 1;
    let x1 = (search.max_x + EPS).floor() as i32 + 1;
    let y0 = (search.min_y - EPS).floor() as i32 - 1;
    let y1 = (search.max_y + EPS).floor() as i32 + 1;
    let z0 = (search.min_z - EPS).floor() as i32 - 1;
    let z1 = (search.max_z + EPS).floor() as i32 + 1;
    let has_pistons = getter.has_moving_pistons();
    let mut group = [const { MaybeUninit::<Aabb>::uninit() }; VOXEL_MAX_PARTS];
    let mut cont = true;
    // `BlockCollisions` walks `BlockPos.betweenClosed` over the search box (x fastest, then y,
    // then z): the visit order is observable when a face push-back under `1e-7` survives only if
    // the colliding shape is last (`Shapes.collide`), so the loops nest z → y → x like vanilla.
    for z in z0..=z1 {
        for y in y0..=y1 {
            for x in x0..=x1 {
                if !cont {
                    return;
                }
                // Cursor3D shell classification: count of axes on the outer
                // face. 3 = corner (never collides), 1 = face, 2 = edge.
                let mut shell = 0;
                if x == x0 || x == x1 {
                    shell += 1;
                }
                if y == y0 || y == y1 {
                    shell += 1;
                }
                if z == z0 || z == z1 {
                    shell += 1;
                }
                if shell == 3 || (shell == 2 && !has_pistons) {
                    continue;
                }
                let pos = BlockPos::new(x, y, z);
                let state: BlockState = getter.block_state(pos);
                let phys = state.physics();
                match phys.collision_class {
                    CollisionClass::Empty => continue,
                    CollisionClass::FullCube => {
                        if shell == 2 || (shell == 1 && !phys.has_large_collision_shape) {
                            continue;
                        }
                        let unit = Aabb::new(
                            x as f64,
                            y as f64,
                            z as f64,
                            x as f64 + 1.0,
                            y as f64 + 1.0,
                            z as f64 + 1.0,
                        );
                        if search.intersects(&unit) {
                            cont = f(pos, &[unit]);
                        }
                        continue;
                    }
                    CollisionClass::StaticShape => {
                        if shell == 2 || (shell == 1 && !phys.has_large_collision_shape) {
                            continue;
                        }
                        // Per-column block offset (bamboo / pointed dripstone):
                        // the extracted shape carries offset(0,0); fold the
                        // delta to this column's offset into the world move
                        // below — no shifted copy is materialized.
                        let shapes = state.collision_shape();
                        let (off_x, off_z) = state.shape_offset_delta(x, z);
                        assert!(
                            shapes.len() <= VOXEL_MAX_PARTS,
                            "collision shape has {} boxes, max {VOXEL_MAX_PARTS}",
                            shapes.len()
                        );
                        for (dst, part) in group[..shapes.len()].iter_mut().zip(shapes) {
                            dst.write(part.moved(x as f64 + off_x, y as f64, z as f64 + off_z));
                        }
                        // SAFETY: `group[..shapes.len()]` were just initialized.
                        let world: &[Aabb] = unsafe {
                            std::slice::from_raw_parts(group.as_ptr().cast(), shapes.len())
                        };
                        if world.iter().any(|b| search.intersects(b)) {
                            cont = f(pos, world);
                        }
                        continue;
                    }
                    CollisionClass::Special => {}
                }
                let special = special_blocks();
                let block = Some(state.block());
                if shell == 2 && block != special.moving_piston {
                    continue;
                }
                let moving: Vec<Aabb> = if block == special.moving_piston {
                    getter.moving_piston_shapes(pos).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let shapes: &[Aabb] = if block == special.scaffolding {
                    scaffolding_shape(state, pos, ctx)
                } else if block == special.powder_snow {
                    powder_snow_shape(pos, ctx)
                } else if block == special.lava {
                    lava_standing_shape(state, pos, getter, ctx)
                } else if block == special.moving_piston {
                    moving.as_slice()
                } else {
                    state.collision_shape()
                };
                if shapes.is_empty() {
                    continue;
                }
                if shell == 1 && !phys.has_large_collision_shape {
                    continue;
                }
                if is_full_cube(shapes) {
                    let unit = Aabb::new(
                        x as f64,
                        y as f64,
                        z as f64,
                        x as f64 + 1.0,
                        y as f64 + 1.0,
                        z as f64 + 1.0,
                    );
                    if search.intersects(&unit) {
                        cont = f(pos, &[unit]);
                    }
                    continue;
                }
                assert!(
                    shapes.len() <= VOXEL_MAX_PARTS,
                    "collision shape has {} boxes, max {VOXEL_MAX_PARTS}",
                    shapes.len()
                );
                for (dst, part) in group[..shapes.len()].iter_mut().zip(shapes) {
                    dst.write(part.moved(x as f64, y as f64, z as f64));
                }
                // SAFETY: `group[..shapes.len()]` were just initialized.
                let world: &[Aabb] =
                    unsafe { std::slice::from_raw_parts(group.as_ptr().cast(), shapes.len()) };
                if world.iter().any(|b| search.intersects(b)) {
                    cont = f(pos, world);
                }
            }
        }
    }
}

/// `ScaffoldingBlock.getCollisionShape` (ScaffoldingBlock).
/// The extracted `collision` column is the `CollisionContext.empty()`
/// evaluation (`SHAPE_UNSTABLE` baked in), so we re-evaluate per entity:
/// - entity above the block top and not descending → `SHAPE_STABLE`
///   (posts + top slab, full walkable lattice)
/// - `bottom=true && distance!=0` unstable base and the entity is above the
///   lip of the block below → `SHAPE_UNSTABLE_BOTTOM` (2px bottom slab)
/// - otherwise → `Shapes.empty()` (walk through, climb inside)
fn scaffolding_shape(state: BlockState, pos: BlockPos, ctx: Option<EntityCtx>) -> &'static [Aabb] {
    let Some(ctx) = ctx else {
        // `CollisionContext.empty()` → `isAbove` returns `defaultValue`
        // (true for both `Shapes.block()` and `SHAPE_BELOW_BLOCK` calls) and
        // `isDescending` is false → `SHAPE_STABLE`. `empty()` never has an
        // entity, so no bottom check is meaningful; the stable shape is the
        // conservative answer vanilla also returns for `getShape` misses.
        return state.collision_shape();
    };
    if ctx.is_above(1.0, pos.y) && !ctx.descending {
        return state.collision_shape();
    }
    // `SHAPE_BELOW_BLOCK.max(Y)` = `Shapes.block()` moved down 1 → top at 0.
    if state.property("bottom") == Some("true")
        && state.property("distance").is_some_and(|d| d != "0")
        && ctx.is_above(0.0, pos.y)
    {
        // `SHAPE_UNSTABLE_BOTTOM` = `Block.column(16, 0, 2)` — a 2px slab at
        // the block's base (vanilla keeps entities standing on the rim).
        const UNSTABLE_BOTTOM: [Aabb; 1] = [Aabb::new(0.0, 0.0, 0.0, 1.0, 0.125, 1.0)];
        return &UNSTABLE_BOTTOM;
    }
    &[]
}

/// `PowderSnowBlock.getCollisionShape` (PowderSnowBlock) —
/// same `EntityCollisionContext` gating:
/// - `entity.fallDistance > 2.5` → `FALLING_COLLISION_SHAPE` (0.9 box)
/// - `canEntityWalkOnPowderSnow` + entity above the top + not descending →
///   the full block (`super.getCollisionShape` = `Shapes.block()`)
/// - otherwise → `Shapes.empty()` (entities sink through and freeze).
fn powder_snow_shape(pos: BlockPos, ctx: Option<EntityCtx>) -> &'static [Aabb] {
    const EMPTY: [Aabb; 0] = [];
    const FALLING: [Aabb; 1] = [Aabb::new(0.0, 0.0, 0.0, 1.0, 0.9, 1.0)];
    const FULL: [Aabb; 1] = [Aabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0)];
    let Some(ctx) = ctx else { return &EMPTY };
    if ctx.fall_distance > 2.5 {
        return &FALLING;
    }
    if ctx.can_walk_on_powder_snow && ctx.is_above(1.0, pos.y) && !ctx.descending {
        return &FULL;
    }
    &EMPTY
}

/// `LiquidBlock.getCollisionShape` (`LiquidBlock`) —
/// the lava half a strider stands on. Vanilla's shape is
/// `Strider.getLiquidCollisionShape()` = `Block.column(16, 0, 8)`
/// (`Strider`) filtered by
/// `EntityCollisionContext.canStandOnFluid(fluidAbove, fluid)`:
/// `LivingEntity.canStandOnFluid(fluid)` AND
/// `!fluidAbove.getType().isSame(fluid.getType())`
/// (`EntityCollisionContext`), plus
/// `context.isAbove(shape, pos, true)`.
///
/// In the extractor's terms: the state is a lava source (fluid
/// family lava with the `level` property `0`), the entity can
/// stand on lava, the entity bottom is above the block's
/// half-block top (`y + 0.5 - 1e-5`), and the block above is
/// not lava. Any other case yields `Shapes.empty()` (the
/// flowing states, `level != 0`, always yield empty per
/// `LiquidBlock`).
fn lava_standing_shape(
    state: BlockState,
    pos: BlockPos,
    getter: &dyn BlockGetter,
    ctx: Option<EntityCtx>,
) -> &'static [Aabb] {
    const EMPTY: [Aabb; 0] = [];
    // `Block.column(16, 0, 8)` — the 8/16-tall column
    /// `Strider.getLiquidCollisionShape` reports.
    const STANDING: [Aabb; 1] = [Aabb::new(0.0, 0.0, 0.0, 1.0, 0.5, 1.0)];
    let Some(ctx) = ctx else { return &EMPTY };
    // `state.getValue(LEVEL) != 0 → Shapes.empty()`
    // (`LiquidBlock`): only a source block (level 0)
    // can be stood on.
    let is_source = state
        .property("level")
        .is_some_and(|l| l == "0")
        && {
            let p = state.physics();
            // 26.4 `minecraft:fluid` ids: 0 = empty, 1 = water, 2 = lava.
            p.fluid_type == 2
        };
    if !is_source {
        return &EMPTY;
    }
    // `canStandOnFluid(fluidAbove, state)` + `isAbove(shape, pos, true)`.
    if !ctx.can_stand_on_lava || !ctx.is_above(0.5, pos.y) {
        return &EMPTY;
    }
    // `!fluidStateAbove.getType().isSame(fluid.getType())` — the
    // fluid above must not be lava (flowing or source).
    let above = getter.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z));
    let p_above = above.physics();
    if p_above.fluid_type == 2 {
        return &EMPTY;
    }
    &STANDING
}

/// `BlockBehaviour.largeCollisionShape`: any collision-shape bound outside
/// `[0, 1]` on any axis (fences, walls, …).
#[allow(dead_code)]
fn is_large_collision_shape(state: BlockState) -> bool {
    state.collision_shape().iter().any(|b| {
        b.min_x < 0.0 || b.min_y < 0.0 || b.min_z < 0.0 || b.max_x > 1.0 || b.max_y > 1.0 || b.max_z > 1.0
    })
}

/// Full-cube fast path: exactly one box spanning the whole voxel.
fn is_full_cube(shapes: &[Aabb]) -> bool {
    shapes.len() == 1
        && {
            let b = &shapes[0];
            b.min_x <= 0.0 && b.min_y <= 0.0 && b.min_z <= 0.0 && b.max_x >= 1.0 && b.max_y >= 1.0 && b.max_z >= 1.0
        }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn voxel_collide_one_matches_general_grid() {
        let moving = Aabb::new(1.0, 2.0, 3.0, 1.6, 3.8, 3.6);
        let deltas = [-5.0, -1.0, -EPS * 2.0, -EPS, -EPS * 0.5, 0.0, EPS * 0.5, EPS, EPS * 2.0, 1.0, 5.0];
        let boxes = [
            Aabb::new(0.0, 0.0, 0.0, 1.0, 2.0, 3.0),
            Aabb::new(1.6, 2.0, 3.0, 2.6, 3.8, 3.6), // touching +X
            Aabb::new(1.6 + EPS * 0.5, 2.0, 3.0, 2.6, 3.8, 3.6),
            Aabb::new(1.6 - EPS * 0.5, 2.0, 3.0, 2.6, 3.8, 3.6),
            Aabb::new(0.0, 2.0, 3.0, 1.0 - EPS * 0.5, 3.8, 3.6),
            Aabb::new(1.0, 2.0, 3.0, 1.0 + EPS * 0.5, 3.8, 3.6), // degenerate thin
            Aabb::new(-f64::INFINITY, -f64::INFINITY, -f64::INFINITY, 1.0, f64::INFINITY, 3.0),
            Aabb::new(2.0, -f64::INFINITY, -f64::INFINITY, f64::INFINITY, f64::INFINITY, f64::INFINITY),
        ];
        for axis in [Axis::X, Axis::Y, Axis::Z] {
            for b in &boxes {
                for &d in &deltas {
                    let want = voxel_collide_n::<2>(axis, moving, std::slice::from_ref(b), d);
                    let got = voxel_collide_one(axis, moving, b, d);
                    assert_eq!(got.to_bits(), want.to_bits(), "axis={axis:?} b={b:?} d={d}");
                }
            }
        }
        // Random fuzz around edges and EPS boundaries.
        let mut s = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            s.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };
        let mut rf = |lo: f64, hi: f64| lo + (hi - lo) * ((next() >> 11) as f64 / (1u64 << 53) as f64);
        for _ in 0..10_000 {
            let x0 = rf(0.0, 3.0);
            let y0 = rf(1.0, 5.0);
            let z0 = rf(2.0, 5.0);
            let b = Aabb::new(x0, y0, z0, x0 + rf(0.0, 2.0), y0 + rf(0.0, 2.0), z0 + rf(0.0, 2.0));
            let d = rf(-4.0, 4.0);
            for axis in [Axis::X, Axis::Y, Axis::Z] {
                let want = voxel_collide_n::<2>(axis, moving, std::slice::from_ref(&b), d);
                let got = voxel_collide_one(axis, moving, &b, d);
                assert_eq!(got.to_bits(), want.to_bits(), "axis={axis:?} b={b:?} d={d}");
            }
        }
    }

    #[test]
    fn collides_with_anything_new_treats_multibox_block_as_single_shape() {
        struct SingleFenceGetter {
            fence_pos: BlockPos,
            fence: BlockState,
            other_pos: BlockPos,
            stone: BlockState,
            air: BlockState,
        }
        impl BlockGetter for SingleFenceGetter {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos == self.fence_pos {
                    self.fence
                } else if pos == self.other_pos {
                    self.stone
                } else {
                    self.air
                }
            }
        }

        // Pick an L-shaped connected oak fence (north + east) whose collision
        // shape has >= 2 distinct boxes (e.g. north arm/post + east arm).
        let air = mc_data::block::Block::from_name("minecraft:air")
            .expect("air")
            .default_state();
        let fence_block = mc_data::block::Block::from_name("minecraft:oak_fence").expect("oak_fence");
        let fence = fence_block
            .states()
            .map(BlockState)
            .find(|s| {
                s.property("north") == Some("true")
                    && s.property("south") == Some("false")
                    && s.property("east") == Some("true")
                    && s.property("west") == Some("false")
            })
            .expect("north+east connected oak fence state");
        let shapes = fence.collision_shape();
        assert!(shapes.len() >= 2, "expected multi-box fence shape, got {}", shapes.len());

        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .expect("stone")
            .default_state();
        let fence_pos = BlockPos::new(0, 64, 0);
        let other_pos = BlockPos::new(2, 64, 0);
        let getter = SingleFenceGetter {
            fence_pos,
            fence,
            other_pos,
            stone,
            air,
        };

        // Construct a box touching ONLY the north arm (x in 0.375..0.625, z near 0.1)
        // and moving to touch ONLY the east arm (x near 0.9, z in 0.375..0.625) of the
        // exact same fence block.
        let old_box = Aabb::new(0.4, 64.2, 0.02, 0.6, 64.8, 0.25);
        let new_box = Aabb::new(0.75, 64.2, 0.4, 0.98, 64.8, 0.6);
        assert!(
            !collides_with_anything_new(old_box, new_box, &getter, &[], None),
            "moving between sub-boxes of the same fence block must not count as a new collision"
        );

        // Moving from the fence into a separate stone block MUST count as a new collision.
        let into_stone = Aabb::new(2.1, 64.2, 0.1, 2.5, 64.8, 0.5);
        assert!(
            collides_with_anything_new(old_box, into_stone, &getter, &[], None),
            "entering a different solid block must still count as a new collision"
        );
    }

    /// Empty world with only a world border collision shape around `(0..10, -100..100)`.
    struct BorderOnly(BorderBox);

    impl BlockGetter for BorderOnly {
        fn block_state(&self, _pos: BlockPos) -> BlockState {
            BlockState::AIR
        }

        fn collision_border(&self) -> Option<BorderBox> {
            Some(self.0)
        }
    }

    #[test]
    fn collides_with_anything_new_includes_the_world_border() {
        let getter = BorderOnly(BorderBox {
            min_x: 0.0,
            min_z: -100.0,
            max_x: 10.0,
            max_z: 100.0,
        });
        // A player box (0.6 wide) inside the footprint crossing the east wall at x = 10.
        let inside = Aabb::new(9.3, 64.0, -0.3, 9.9, 65.8, 0.3);
        let into_wall = Aabb::new(9.6, 64.0, -0.3, 10.2, 65.8, 0.3);
        assert!(
            collides_with_anything_new(inside, into_wall, &getter, &[], None),
            "a slow move from inside into the border wall is a new collision"
        );
        // Moving away from the wall stays clear of the border shape.
        let away = Aabb::new(9.0, 64.0, -0.3, 9.6, 65.8, 0.3);
        assert!(
            !collides_with_anything_new(inside, away, &getter, &[], None),
            "moving inside away from the wall must stay allowed"
        );
        // A box already outside the border is already colliding with the border
        // shape: walking outside (even into a neighbouring wall cell) or inward
        // into the footprint is never a new collision.
        let outside = Aabb::new(-0.8, 64.0, -0.3, -0.2, 65.8, 0.3);
        let outside_along = Aabb::new(-0.8, 64.0, 0.2, -0.2, 65.8, 0.8);
        assert!(
            !collides_with_anything_new(outside, outside_along, &getter, &[], None),
            "walking outside the border must not be falsely blocked"
        );
        let inward = Aabb::new(0.0, 64.0, -0.3, 0.6, 65.8, 0.3);
        assert!(
            !collides_with_anything_new(outside, inward, &getter, &[], None),
            "walking inward from outside the border must be allowed"
        );
        let inside_from_outside = Aabb::new(0.5, 64.0, -0.3, 1.1, 65.8, 0.3);
        assert!(
            !collides_with_anything_new(outside, inside_from_outside, &getter, &[], None),
            "crossing from outside into the footprint must be allowed"
        );
    }
}
