//! Block raycasts: `BlockGetter.clip` / `traverseBlocks` plus the
//! `VoxelShape.clip` inside-start rule.
//! (`BlockGetter`,
//! `ClipContext`,
//! `VoxelShape`,
//! `AABB`.)

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use crate::{AabbExt, BlockGetter, Face};

/// Which block shape the ray tests, vanilla `ClipContext.Block` (26.1.2 has
/// `COLLIDER`, `OUTLINE`, `VISUAL`, `FALLDAMAGE_RESETTING` — no `SUFFOCATING`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeMode {
    /// `getCollisionShape` — entity movement, projectiles, attacks.
    Collider,
    /// `getShape` (outline) — player block picking.
    Outline,
    /// `ClipContext.Block.FALLDAMAGE_RESETTING` (`ClipContext`):
    /// a full cube on `minecraft:fall_damage_resetting` blocks, empty
    /// everywhere else. `Entity.move` probes this to reset fall distance on
    /// landings of at least one block (`Entity`). The tag's
    /// player-only branches (end gateways/portals, nether portals with zero
    /// delay) are not covered — the mover here is never a player.
    FallDamageResetting,
}

/// Which fluids the ray can hit, vanilla `ClipContext.Fluid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FluidMode {
    /// No fluids.
    None,
    /// Source blocks only (`FluidState.isSource()`).
    SourceOnly,
    /// Any non-empty fluid (`!isEmpty()`).
    Any,
    /// Water-tagged fluids only (`FluidTags.WATER`).
    Water,
}

/// Ray hit, vanilla `BlockHitResult` fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockHit {
    /// Voxel that was hit.
    pub pos: BlockPos,
    /// Face entered (opposing travel), or the override face. For start-inside
    /// hits: `approximate_nearest(travel).opposite()` with `inside = true`.
    pub face: Face,
    /// Exact hit location.
    pub location: Vec3,
    /// The ray started inside the shape (`VoxelShape.clip` probe rule).
    pub inside: bool,
    /// The hit is the world border, not a block (`BlockHitResult.isWorldBorderHit`,
    /// `BlockHitResult`), set by [`clip_including_border`].
    pub world_border: bool,
}

/// The max-edge margin `WorldBorder.clampVec3ToBound` keeps off the wall
/// (`WorldBorder.CLAMP_EPSILON`).
const BORDER_EDGE_EPS: f64 = 9.999999747378752E-6;

/// A rejected clamp domain: `min > max`. Java's `Math.clamp` throws
/// `IllegalArgumentException` for this range; the checked clamp surfaces it
/// as a value instead of panicking. Carries the offending bounds so callers
/// (the parity probe/oracle pair) can report the invalid domain explicitly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InvertedClampRange {
    pub min: f64,
    pub max: f64,
}

/// Checked clamp with `Math.clamp` semantics: `Err` iff `min > max` (NaN
/// bounds never invert — every comparison is false — so they fall through
/// to the value branch exactly like Java). Never panics.
pub fn clamp_checked(value: f64, min: f64, max: f64) -> Result<f64, InvertedClampRange> {
    if min > max {
        return Err(InvertedClampRange { min, max });
    }
    Ok(if value < min { min } else if value > max { max } else { value })
}

/// A world border's XZ extent: `WorldBorder.getMinX/getMaxX/getMinZ/getMaxZ`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderBox {
    pub min_x: f64,
    pub min_z: f64,
    pub max_x: f64,
    pub max_z: f64,
}

impl BorderBox {
    /// `WorldBorder.isWithinBounds(double, double)` at zero margin (`WorldBorder`).
    pub fn is_within_xz(&self, x: f64, z: f64) -> bool {
        x >= self.min_x && x < self.max_x && z >= self.min_z && z < self.max_z
    }

    /// `WorldBorder.clampVec3ToBound` (`WorldBorder`), X and Z: `Mth.clamp` into the box,
    /// the max edge pulled in by the vanilla `9.999999747378752E-6`. `Mth.clamp`'s
    /// `v < lo ? lo : v > hi ? hi : v` never panics on an inverted box: a box
    /// narrower than the epsilon falls back to that order (min first). This is
    /// the runtime path (`clip_including_border`); parity callers that must
    /// report the invalid domain use [`Self::clamp_xz_checked`] instead.
    pub fn clamp_xz(&self, x: f64, z: f64) -> (f64, f64) {
        let mth = |v: f64, lo: f64, hi: f64| if v < lo { lo } else if v > hi { hi } else { v };
        (
            mth(x, self.min_x, self.max_x - BORDER_EDGE_EPS),
            mth(z, self.min_z, self.max_z - BORDER_EDGE_EPS),
        )
    }

    /// Checked [`Self::clamp_xz`]: `Err` (X axis first) when a wall pair is
    /// narrower than the epsilon margin, i.e. `min > max - epsilon`, the
    /// domain Java's `Math.clamp` rejects. Valid ranges clamp identically
    /// to [`Self::clamp_xz`].
    pub fn clamp_xz_checked(&self, x: f64, z: f64) -> Result<(f64, f64), InvertedClampRange> {
        Ok((
            clamp_checked(x, self.min_x, self.max_x - BORDER_EDGE_EPS)?,
            clamp_checked(z, self.min_z, self.max_z - BORDER_EDGE_EPS)?,
        ))
    }

    /// `WorldBorder.isWithinBounds(double, double, double)` (`WorldBorder`): the box grown by `margin` on every side.
    pub fn is_within_margin(&self, x: f64, z: f64, margin: f64) -> bool {
        x >= self.min_x - margin && x < self.max_x + margin && z >= self.min_z - margin && z < self.max_z + margin
    }

    /// `WorldBorder.isInsideCloseToBorder(source, boundingBox)` (`WorldBorder`) for a source at `(x, z)`
    /// whose swept box is `x_size` by `z_size`: the source is within twice the larger of the box's two sizes (at least 1)
    /// of a wall, and inside the box grown by that size. `getDistanceToBorder` is the smallest distance to the four walls.
    pub fn is_inside_close_to_border(&self, x: f64, z: f64, x_size: f64, z_size: f64) -> bool {
        let bb_max = x_size.abs().max(z_size.abs()).max(1.0);
        let distance = (z - self.min_z).min(self.max_z - z).min(x - self.min_x).min(self.max_x - x);
        distance < bb_max * 2.0 && self.is_within_margin(x, z, bb_max)
    }

    /// The footprint of `WorldBorder.getCollisionShape()` (`WorldBorder`, `StaticBorderExtent.getCollisionShape`
    /// ): `floor(min)` to `ceil(max)` on X and Z. Everything outside this footprint is solid.
    pub fn collision_footprint(&self) -> (f64, f64, f64, f64) {
        (self.min_x.floor(), self.min_z.floor(), self.max_x.ceil(), self.max_z.ceil())
    }
}

/// Vanilla `CollisionGetter.clipIncludingBorder` (`CollisionGetter`): [`clip_blocks`],
/// except that a ray which starts inside the world border and ends (at its block hit, or at `to` on
/// a miss) outside it stops on the border. The stop is `WorldBorder.clampVec3ToBound` of that end,
/// reported with `world_border: true` on the face the ray crossed (`Direction.getApproximateNearest`
/// of the travel). A getter with no border gets plain [`clip_blocks`].
#[inline(always)]
pub fn clip_including_border<G: BlockGetter>(
    from: Vec3,
    to: Vec3,
    getter: &G,
    mode: ShapeMode,
    fluid: FluidMode,
) -> Option<BlockHit> {
    clip_including_border_dyn(from, to, getter, mode, fluid)
}

/// Non-generic core of [`clip_including_border`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn clip_including_border_dyn(
    from: Vec3,
    to: Vec3,
    getter: &dyn BlockGetter,
    mode: ShapeMode,
    fluid: FluidMode,
) -> Option<BlockHit> {
    let hit = clip_blocks_dyn(from, to, getter, mode, fluid);
    let Some(border) = getter.world_border() else {
        return hit;
    };
    if !border.is_within_xz(from.x, from.z) {
        return hit;
    }
    let end = hit.map_or(to, |h| h.location);
    if border.is_within_xz(end.x, end.z) {
        return hit;
    }
    let travel = Vec3::new(end.x - from.x, end.y - from.y, end.z - from.z);
    let (x, z) = border.clamp_xz(end.x, end.z);
    let location = Vec3::new(x, end.y, z);
    Some(BlockHit {
        pos: BlockPos::new(location.x.floor() as i32, location.y.floor() as i32, location.z.floor() as i32),
        face: Face::approximate_nearest(travel),
        location,
        inside: false,
        world_border: true,
    })
}

/// Vanilla `BlockGetter.clip`: voxel-traverse `from → to` and return the
/// first non-null per-voxel hit (block shape wins ties against fluid,
/// `dB <= dF`).
///
/// * `mode` selects the collision vs outline shape.
/// * `fluid` selects fluid testing; fluid surfaces use `fluid_height_at`
///   (`FlowingFluid.getHeight`: same-fluid-above → full cube, else
///   `amount/8`), positioned at the voxel base.
/// * Ray-vs-shape uses the `VoxelShape.clip` rule (null for zero-length and
///   empty shapes): probe `from + diff * 0.001`; if the probe sits inside
///   the shape the hit is start-inside, else the nearest `Aabb.clip` face.
/// * Miss faces point back along the ray (`approximate_nearest(from - to)`),
///   matching vanilla's miss factory.
/// * Both ends are shrunk by `lerp(-1e-7)` before traversal, so rays
///   starting exactly on a boundary don't immediately hit the voxel behind.
#[inline(always)]
pub fn clip_blocks<G: BlockGetter>(
    from: Vec3,
    to: Vec3,
    getter: &G,
    mode: ShapeMode,
    fluid: FluidMode,
) -> Option<BlockHit> {
    clip_blocks_dyn(from, to, getter, mode, fluid)
}

/// Non-generic core of [`clip_blocks`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn clip_blocks_dyn(
    from: Vec3,
    to: Vec3,
    getter: &dyn BlockGetter,
    mode: ShapeMode,
    fluid: FluidMode,
) -> Option<BlockHit> {
    if from == to {
        return None;
    }
    // A non-finite endpoint (an upstream velocity explosion) must not enter
    // the voxel walk: with `dx = ±inf` the step `tdx = sx / dx` is 0, so
    // `tmx` never passes 1.0 and the loop would advance one voxel per
    // iteration forever (the `f64::MAX` sentinel below covers only
    // *zero*-motion axes). NaN rays already end on the first loop condition
    // (all comparisons false); every non-finite ray takes the same miss.
    if !(from.x.is_finite()
        && from.y.is_finite()
        && from.z.is_finite()
        && to.x.is_finite()
        && to.y.is_finite()
        && to.z.is_finite())
    {
        return None;
    }
    // Vanilla endpoint shrink: `lerp(-1e-7, a, b) = a + -1e-7 * (b - a)`.
    let shrink = 1e-7f64;
    let fx = from.x + shrink * (to.x - from.x);
    let fy = from.y + shrink * (to.y - from.y);
    let fz = from.z + shrink * (to.z - from.z);
    let tx = to.x + shrink * (from.x - to.x);
    let ty = to.y + shrink * (from.y - to.y);
    let tz = to.z + shrink * (from.z - to.z);

    let mut cx = fx.floor() as i32;
    let mut cy = fy.floor() as i32;
    let mut cz = fz.floor() as i32;

    if let Some(hit) = voxel_hit(from, to, BlockPos::new(cx, cy, cz), getter, mode, fluid) {
        return Some(hit);
    }

    let dx = tx - fx;
    let dy = ty - fy;
    let dz = tz - fz;
    let sx = sign(dx);
    let sy = sign(dy);
    let sz = sign(dz);
    // Vanilla uses `Double.MAX_VALUE`, not infinity: on an axis with no
    // motion and a start exactly on a block boundary (frac = 0), `INF * 0`
    // would be NaN and the loop below would never advance (axis-aligned
    // ray from an integer coordinate, e.g. looking straight down at x=10).
    let tdx = if sx == 0 { f64::MAX } else { sx as f64 / dx };
    let tdy = if sy == 0 { f64::MAX } else { sy as f64 / dy };
    let tdz = if sz == 0 { f64::MAX } else { sz as f64 / dz };
    let mut tmx = tdx * if sx > 0 { 1.0 - frac(fx) } else { frac(fx) };
    let mut tmy = tdy * if sy > 0 { 1.0 - frac(fy) } else { frac(fy) };
    let mut tmz = tdz * if sz > 0 { 1.0 - frac(fz) } else { frac(fz) };

    // Tie-breaks match vanilla exactly: X < Y → X else Z; Y < Z → Y else Z.
    while tmx <= 1.0 || tmy <= 1.0 || tmz <= 1.0 {
        if tmx < tmy {
            if tmx < tmz {
                cx += sx;
                tmx += tdx;
            } else {
                cz += sz;
                tmz += tdz;
            }
        } else if tmy < tmz {
            cy += sy;
            tmy += tdy;
        } else {
            cz += sz;
            tmz += tdz;
        }
        if let Some(hit) = voxel_hit(from, to, BlockPos::new(cx, cy, cz), getter, mode, fluid) {
            return Some(hit);
        }
    }
    None
}

#[inline]
fn sign(d: f64) -> i32 {
    if d == 0.0 {
        0
    } else if d > 0.0 {
        1
    } else {
        -1
    }
}

/// Vanilla `Mth.frac`: `num - lfloor(num)` (floor, not truncation — correct
/// for negative coordinates).
#[inline]
fn frac(n: f64) -> f64 {
    n - n.floor()
}

/// Per-voxel consumer of `BlockGetter.clip`: block shape hit vs fluid shape
/// hit, block wins ties (`<=`). Single `block_state` fetch per voxel.
fn voxel_hit(
    from: Vec3,
    to: Vec3,
    pos: BlockPos,
    getter: &dyn BlockGetter,
    mode: ShapeMode,
    fluid: FluidMode,
) -> Option<BlockHit> {
    let state = getter.block_state(pos);
    if state.is_air() {
        return None;
    }
    let block_hit = match mode {
        // Offset blocks raycast against their per-column shifted shape
        // (stack-buffered visitor — no allocation per voxel).
        ShapeMode::Collider => {
            state.with_collision_shape_at(pos.x, pos.z, |parts| shape_clip(parts, from, to, pos))
        }
        ShapeMode::Outline => {
            state.with_outline_shape_at(pos.x, pos.z, |parts| shape_clip(parts, from, to, pos))
        }
        // `ClipContext.Block.FALLDAMAGE_RESETTING` (`ClipContext`):
        // `Shapes.block()` on `minecraft:fall_damage_resetting` blocks.
        ShapeMode::FallDamageResetting => {
            const CUBE: [mc_data::math::Aabb; 1] = [mc_data::math::Aabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0)];
            let tagged = mc_data::tags::block_contains("minecraft:fall_damage_resetting", state.block().0);
            shape_clip(if tagged { &CUBE } else { &[] }, from, to, pos)
        }
    };
    let fluid_hit = fluid_clip(getter, pos, state, from, to, fluid);
    match (block_hit, fluid_hit) {
        (Some(b), Some(f)) => {
            let db = dist_sqr(from, b.location);
            let df = dist_sqr(from, f.location);
            Some(if db <= df { b } else { f })
        }
        (Some(b), None) => Some(b),
        (None, Some(f)) => Some(f),
        (None, None) => None,
    }
}

/// `VoxelShape.clip(from, to, pos)`: null when empty or the segment is
/// shorter than `1e-7` (squared); start-inside probe at `from + diff*0.001`
/// (`isFullWide` → inside hit facing `approximate_nearest(diff).opposite()`,
/// note: NOT `getDirection`); else best `AABB.clip` over the moved boxes.
fn shape_clip(parts: &[mc_data::math::Aabb], from: Vec3, to: Vec3, pos: BlockPos) -> Option<BlockHit> {
    if parts.is_empty() {
        return None;
    }
    let diff = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    if diff.x * diff.x + diff.y * diff.y + diff.z * diff.z < 1e-7 {
        return None;
    }
    let probe = Vec3::new(from.x + diff.x * 0.001, from.y + diff.y * 0.001, from.z + diff.z * 0.001);
    let lx = probe.x - pos.x as f64;
    let ly = probe.y - pos.y as f64;
    let lz = probe.z - pos.z as f64;
    for part in parts {
        if lx >= part.min_x && lx < part.max_x && ly >= part.min_y && ly < part.max_y && lz >= part.min_z && lz < part.max_z {
            return Some(BlockHit {
                pos,
                face: Face::approximate_nearest(diff).opposite(),
                location: probe,
                inside: true,
                world_border: false,
            });
        }
    }
    let mut best: Option<BlockHit> = None;
    let mut best_d = f64::INFINITY;
    for part in parts {
        let world_box = part.moved(pos.x as f64, pos.y as f64, pos.z as f64);
        if let Some((loc, face)) = world_box.clip(from, to) {
            let d = dist_sqr(from, loc);
            if d < best_d {
                best_d = d;
                best = Some(BlockHit { pos, face, location: loc, inside: false, world_border: false });
            }
        }
    }
    best
}

/// Fluid ray hit: surface box `pos.y .. pos.y + height` tested with
/// `AABB.clip` (equivalent to `fluidShape.clip` for `FlowingFluid`
/// height shapes).
fn fluid_clip(
    getter: &dyn BlockGetter,
    pos: BlockPos,
    state: BlockState,
    from: Vec3,
    to: Vec3,
    mode: FluidMode,
) -> Option<BlockHit> {
    if mode == FluidMode::None {
        return None;
    }
    let phys = state.physics();
    if !phys.has_fluid {
        return None;
    }
    let wanted = match mode {
        FluidMode::None => return None,
        FluidMode::SourceOnly => phys.fluid_source,
        FluidMode::Any => true,
        FluidMode::Water => is_water_fluid(phys.fluid_type),
    };
    if !wanted {
        return None;
    }
    let h = getter.fluid_height_at(pos);
    if h <= 0.0 {
        return None;
    }
    // The fluid shape is `Shapes.box(0, 0, 0, 1, h, 1)` in block-local space (`FluidState.getShape`); vanilla clips it as a
    // `VoxelShape` (`VoxelShape.clip`, VoxelShape), whose start-inside probe at `from + 0.001 * diff` gives an
    // inside hit when the ray starts in the fluid. `AABB.clip` alone misses that case (`getDirection` needs an entry face at
    // s > 0), so an entity standing in water with a falling-reset clip never resets its fall distance.
    let surface = mc_data::math::Aabb::new(0.0, 0.0, 0.0, 1.0, h.clamp(0.0, 1.0), 1.0);
    shape_clip(&[surface], from, to, pos)
}

#[inline]
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

/// Whether a `minecraft:fluid` protocol id is water
/// (26.4: `minecraft:empty` = 0, `minecraft:water` = 1, `minecraft:lava` = 2).
fn is_water_fluid(fluid_type: u16) -> bool {
    fluid_type == 1
}
