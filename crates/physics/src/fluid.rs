//! Fluid queries, stuck-block multipliers, and block factor lookups.
//!
//! Vanilla sources: `Entity`
//! (`getBlockSpeedFactor`, `getBlockJumpFactor`, `getOnPos`),
//! `EntityFluidInteraction` (fluid scan),
//! `WebBlock`,
//! `PowderSnowBlock`, `SweetBerryBushBlock`, `HoneyBlock`,
//! `BlockBehaviour` (friction/speed/jump defaults).

use std::sync::LazyLock;

use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::{AabbExt, BlockGetter};

/// Packed per-`BlockState` fluid metadata (~28 KiB L1-resident LUT).
/// - bits 0..2: fluid kind (0 = none, 1 = water, 2 = lava)
/// - bits 2..6: fluid_amount (0..=8)
/// - bit 6: falling flow (water/lava with level >= 8)
/// - bit 7: `minecraft:blocks_fluid_flow` tag membership
const LUT_KIND_MASK: u8 = 0b0000_0011;
const LUT_AMOUNT_SHIFT: u8 = 2;
const LUT_AMOUNT_MASK: u8 = 0b0011_1100;
const LUT_FALLING_BIT: u8 = 0b0100_0000;
const LUT_BLOCKS_FLOW_BIT: u8 = 0b1000_0000;

static FLUID_LUT: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    let count = mc_data::block::state_count();
    let water_block = Block::from_name("minecraft:water");
    let lava_block = Block::from_name("minecraft:lava");
    let mut table = vec![0u8; count];
    for id in 0..count {
        let state = BlockState(id as u16);
        let phys = state.physics();
        let mut entry = 0u8;
        if phys.has_fluid {
            let kind_bits = match phys.fluid_type {
                1 => 1u8,
                2 => 2u8,
                _ => 0u8,
            };
            if kind_bits != 0 {
                entry |= kind_bits;
                entry |= (phys.fluid_amount.min(15) << LUT_AMOUNT_SHIFT) & LUT_AMOUNT_MASK;
                let blk = state.block();
                if (Some(blk) == water_block || Some(blk) == lava_block)
                    && state.property("level").and_then(|l| l.parse::<i32>().ok()).is_some_and(|l| l >= 8)
                {
                    entry |= LUT_FALLING_BIT;
                }
            }
        }
        if state.is_in_tag("minecraft:blocks_fluid_flow") {
            entry |= LUT_BLOCKS_FLOW_BIT;
        }
        table[id] = entry;
    }
    table.into_boxed_slice()
});

#[inline(always)]
fn fluid_lut_entry(state: BlockState) -> u8 {
    let table = &*FLUID_LUT;
    table.get(state.0 as usize).copied().unwrap_or(0)
}

struct CachedFluidBlocks {
    water: Option<Block>,
    bubble_column: Option<Block>,
    ice: Option<Block>,
    cobweb: Option<Block>,
    short_dry_grass: Option<Block>,
    sweet_berry_bush: Option<Block>,
    powder_snow: Option<Block>,
    honey_block: Option<Block>,
}

static FLUID_BLOCKS: LazyLock<CachedFluidBlocks> = LazyLock::new(|| CachedFluidBlocks {
    water: Block::from_name("minecraft:water"),
    bubble_column: Block::from_name("minecraft:bubble_column"),
    ice: Block::from_name("minecraft:ice"),
    cobweb: Block::from_name("minecraft:cobweb"),
    short_dry_grass: Block::from_name("minecraft:short_dry_grass"),
    sweet_berry_bush: Block::from_name("minecraft:sweet_berry_bush"),
    powder_snow: Block::from_name("minecraft:powder_snow"),
    honey_block: Block::from_name("minecraft:honey_block"),
});

/// Which fluid a query refers to. Vanilla tracks fluids by `Fluid` type;
/// meetups only needs water vs lava separation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FluidKind {
    Water,
    Lava,
}

/// Whether `aabb` touches the given fluid — vanilla
/// `EntityFluidInteraction.update` scan restricted to a predicate: cells
/// `floor(min) ..= ceil(max)-1` over `box.deflate(0.001)`, fluid kept when
/// `fluidTop >= box.minY` with `fluidTop = y + height`.
///
/// `kind = None` tests any non-empty fluid.
#[inline(always)]
pub fn touches_fluid<G: BlockGetter>(aabb: Aabb, getter: &G, kind: Option<FluidKind>) -> bool {
    touches_fluid_dyn(aabb, getter, kind)
}

/// Non-generic core of [`touches_fluid`], compiled once inside `libmc_physics.rlib`.
///
/// Early-exits on the first matching fluid cell whose top reaches `shrunk.min_y`
/// (`top >= shrunk.min_y` guarantees `top - aabb.min_y >= 0.001 > 0.0`).
#[inline(never)]
pub fn touches_fluid_dyn(aabb: Aabb, getter: &dyn BlockGetter, kind: Option<FluidKind>) -> bool {
    let shrunk = aabb.deflated(0.001, 0.001, 0.001);
    let x0 = shrunk.min_x.floor() as i32;
    let y0 = shrunk.min_y.floor() as i32;
    let z0 = shrunk.min_z.floor() as i32;
    let x1 = shrunk.max_x.ceil() as i32 - 1;
    let y1 = shrunk.max_y.ceil() as i32 - 1;
    let z1 = shrunk.max_z.ceil() as i32 - 1;
    let want_bits = match kind {
        None => 0u8,
        Some(FluidKind::Water) => 1u8,
        Some(FluidKind::Lava) => 2u8,
    };
    let lut = &*FLUID_LUT;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                let entry = lut.get(state.0 as usize).copied().unwrap_or(0);
                let kbits = entry & LUT_KIND_MASK;
                if kbits == 0 || (want_bits != 0 && kbits != want_bits) {
                    continue;
                }
                let h = getter.fluid_height_at(pos);
                if y as f64 + h >= shrunk.min_y {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether the entity box is in water (`wasTouchingWater`).
#[inline(always)]
pub fn is_in_water<G: BlockGetter>(aabb: Aabb, getter: &G) -> bool {
    is_in_water_dyn(aabb, getter)
}

/// Non-generic core of [`is_in_water`], compiled once inside `libmc_physics.rlib`.
#[inline]
pub fn is_in_water_dyn(aabb: Aabb, getter: &dyn BlockGetter) -> bool {
    touches_fluid_dyn(aabb, getter, Some(FluidKind::Water))
}

/// Whether the entity box is in lava.
#[inline(always)]
pub fn is_in_lava<G: BlockGetter>(aabb: Aabb, getter: &G) -> bool {
    is_in_lava_dyn(aabb, getter)
}

/// Non-generic core of [`is_in_lava`], compiled once inside `libmc_physics.rlib`.
#[inline]
pub fn is_in_lava_dyn(aabb: Aabb, getter: &dyn BlockGetter) -> bool {
    touches_fluid_dyn(aabb, getter, Some(FluidKind::Lava))
}

/// `FluidState.is(FluidTags.LAVA)` for the fluid of one block: the block's own fluid, flowing or source.
#[inline]
pub fn is_lava_state(state: BlockState) -> bool {
    (fluid_lut_entry(state) & LUT_KIND_MASK) == 2
}

/// Vanilla `Entity.checkInsideBlocks`' lava test for one move (`Entity`, `LavaFluid.entityInside` through
/// `collidedWithFluid`, `Entity`): a lava cell under the entity's box whose fluid box (`Fluid.getAABB`,
/// `height` tall from the cell floor) the box crosses while it moves from `from` to `to`. `aabb` is the box at `to`.
/// A lava cell the box only touches above its surface does not count.
#[inline(always)]
pub fn lava_contact_moving<G: BlockGetter>(getter: &G, aabb: Aabb, from: Vec3, to: Vec3) -> bool {
    lava_contact_moving_dyn(getter, aabb, from, to)
}

/// Non-generic core of [`lava_contact_moving`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn lava_contact_moving_dyn(getter: &dyn BlockGetter, aabb: Aabb, from: Vec3, to: Vec3) -> bool {
    let shift = Vec3::new(from.x - to.x, from.y - to.y, from.z - to.z);
    let at_from = Aabb::new(
        aabb.min_x + shift.x,
        aabb.min_y + shift.y,
        aabb.min_z + shift.z,
        aabb.max_x + shift.x,
        aabb.max_y + shift.y,
        aabb.max_z + shift.z,
    );
    let min_x = aabb.min_x.min(at_from.min_x).floor() as i32;
    let min_y = aabb.min_y.min(at_from.min_y).floor() as i32;
    let min_z = aabb.min_z.min(at_from.min_z).floor() as i32;
    let max_x = aabb.max_x.max(at_from.max_x).ceil() as i32 - 1;
    let max_y = aabb.max_y.max(at_from.max_y).ceil() as i32 - 1;
    let max_z = aabb.max_z.max(at_from.max_z).ceil() as i32 - 1;
    for x in min_x..=max_x {
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                let pos = BlockPos::new(x, y, z);
                if !is_lava_state(getter.block_state(pos)) {
                    continue;
                }
                let height = getter.fluid_height_at(pos);
                if height <= 0.0 {
                    continue;
                }
                let fluid = Aabb::new(x as f64, y as f64, z as f64, x as f64 + 1.0, y as f64 + height, z as f64 + 1.0);
                if crate::traverse::collided_with_shape_moving_from(from, to, at_from, &[fluid]) {
                    return true;
                }
            }
        }
    }
    false
}

/// Lava contact of an item's block effects for one tick (`Entity.applyEffectsFromBlocks`, `Entity`).
/// `segment` is the movement `Entity.finalMovementsThisTick` holds: `(from, to, requested)`, the last moved tick's
/// `Entity.Movement` with its original request (`Entity`), or `None` before any move. A resting skip replays
/// that segment (`applyEffectsFromBlocksForLastMovements`, `Entity`, `ItemEntity`). `aabb` is
/// the item's box at `to`, its position after this tick.
#[inline(always)]
pub fn item_lava_contact<G: BlockGetter>(getter: &G, aabb: Aabb, to: Vec3, segment: Option<(Vec3, Vec3, Option<Vec3>)>) -> bool {
    item_lava_contact_dyn(getter, aabb, to, segment)
}

/// Non-generic core of [`item_lava_contact`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn item_lava_contact_dyn(getter: &dyn BlockGetter, aabb: Aabb, to: Vec3, segment: Option<(Vec3, Vec3, Option<Vec3>)>) -> bool {
    let Some((from, seg_to, requested)) = segment else {
        return false;
    };
    // The replayed box sits at the segment's end, as `makeBoundingBox(to)` of the recorded movement does.
    let at_seg_to = shifted(aabb, Vec3::new(seg_to.x - to.x, seg_to.y - to.y, seg_to.z - to.z));
    match requested {
        Some(original) => lava_contact_axis_steps(getter, at_seg_to, from, seg_to, original),
        None => lava_contact_moving_dyn(getter, at_seg_to, from, seg_to),
    }
}

/// `Entity.checkInsideBlocks` for a recorded move with its original request (`Entity`): the collided
/// move is checked one axis at a time, Y first and then Z, X or X, Z by the original's horizontal parts
/// (`Direction.axisStepOrder`, `Direction`), each sub-move starting where the last one ended. Each sub-move
/// uses the box at its own end.
fn lava_contact_axis_steps(getter: &dyn BlockGetter, aabb_at_end: Aabb, from: Vec3, to: Vec3, original: Vec3) -> bool {
    let delta = [to.x - from.x, to.y - from.y, to.z - from.z];
    if delta == [0.0; 3] {
        return lava_contact_moving_dyn(getter, aabb_at_end, from, to);
    }
    let order = if original.x.abs() < original.z.abs() { [1, 2, 0] } else { [1, 0, 2] };
    let mut pos = from;
    for axis in order {
        if delta[axis] == 0.0 {
            continue;
        }
        let mut next = pos;
        match axis {
            0 => next.x += delta[0],
            1 => next.y += delta[1],
            _ => next.z += delta[2],
        }
        let at_next = shifted(aabb_at_end, Vec3::new(next.x - to.x, next.y - to.y, next.z - to.z));
        if lava_contact_moving_dyn(getter, at_next, pos, next) {
            return true;
        }
        pos = next;
    }
    false
}

fn shifted(aabb: Aabb, by: Vec3) -> Aabb {
    Aabb::new(aabb.min_x + by.x, aabb.min_y + by.y, aabb.min_z + by.z, aabb.max_x + by.x, aabb.max_y + by.y, aabb.max_z + by.z)
}

/// Whether the entity's eye is inside the fluid (`eyesInside` in the fluid
/// tracker: eye block `==` fluid cell in X/Z and
/// `fluidBottom <= eyeY <= fluidTop`).
#[inline(always)]
pub fn eye_in_fluid<G: BlockGetter>(
    aabb: Aabb,
    eye: Vec3,
    getter: &G,
    kind: Option<FluidKind>,
) -> bool {
    eye_in_fluid_dyn(aabb, eye, getter, kind)
}

/// Non-generic core of [`eye_in_fluid`], compiled once inside `libmc_physics.rlib`.
///
/// Only cells at `(floor(eye.x), y, floor(eye.z))` within the deflated `aabb`
/// and vertically overlapping `eye.y` can satisfy `bottom <= eye.y <= top`,
/// reducing the full AABB scan to 1 cell (2 at exact integer Y).
#[inline(never)]
pub fn eye_in_fluid_dyn(
    aabb: Aabb,
    eye: Vec3,
    getter: &dyn BlockGetter,
    kind: Option<FluidKind>,
) -> bool {
    let shrunk = aabb.deflated(0.001, 0.001, 0.001);
    let x0 = shrunk.min_x.floor() as i32;
    let y0 = shrunk.min_y.floor() as i32;
    let z0 = shrunk.min_z.floor() as i32;
    let x1 = shrunk.max_x.ceil() as i32 - 1;
    let y1 = shrunk.max_y.ceil() as i32 - 1;
    let z1 = shrunk.max_z.ceil() as i32 - 1;
    let ex = eye.x.floor() as i32;
    let ez = eye.z.floor() as i32;
    if ex < x0 || ex > x1 || ez < z0 || ez > z1 {
        return false;
    }
    let y_lo = (eye.y.ceil() as i32 - 1).max(y0);
    let y_hi = (eye.y.floor() as i32).min(y1);
    if y_lo > y_hi {
        return false;
    }
    let want_bits = match kind {
        None => 0u8,
        Some(FluidKind::Water) => 1u8,
        Some(FluidKind::Lava) => 2u8,
    };
    let lut = &*FLUID_LUT;
    for y in y_lo..=y_hi {
        let pos = BlockPos::new(ex, y, ez);
        let state = getter.block_state(pos);
        let entry = lut.get(state.0 as usize).copied().unwrap_or(0);
        let kbits = entry & LUT_KIND_MASK;
        if kbits == 0 || (want_bits != 0 && kbits != want_bits) {
            continue;
        }
        let h = getter.fluid_height_at(pos);
        let bottom = y as f64;
        let top = bottom + h;
        if top >= shrunk.min_y && eye.y >= bottom && eye.y <= top {
            return true;
        }
    }
    false
}

/// Vanilla `Entity.getFluidHeight(tag)`: `max(fluidTop - entityMinY)` over
/// the same scan as [`touches_fluid`]; `0.0` when untouched.
#[inline(always)]
pub fn fluid_height<G: BlockGetter>(aabb: Aabb, getter: &G, kind: FluidKind) -> f64 {
    fluid_height_dyn(aabb, getter, kind)
}

/// Non-generic core of [`fluid_height`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn fluid_height_dyn(aabb: Aabb, getter: &dyn BlockGetter, kind: FluidKind) -> f64 {
    fluid_height_impl(aabb, getter, Some(kind), false).1
}

#[inline(never)]
fn fluid_height_impl(
    aabb: Aabb,
    getter: &dyn BlockGetter,
    kind: Option<FluidKind>,
    _ignore_current: bool,
) -> (f64, f64) {
    let shrunk = aabb.deflated(0.001, 0.001, 0.001);
    let x0 = shrunk.min_x.floor() as i32;
    let y0 = shrunk.min_y.floor() as i32;
    let z0 = shrunk.min_z.floor() as i32;
    let x1 = shrunk.max_x.ceil() as i32 - 1;
    let y1 = shrunk.max_y.ceil() as i32 - 1;
    let z1 = shrunk.max_z.ceil() as i32 - 1;
    let want_bits = match kind {
        None => 0u8,
        Some(FluidKind::Water) => 1u8,
        Some(FluidKind::Lava) => 2u8,
    };
    let lut = &*FLUID_LUT;
    let mut height = 0.0f64;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                let entry = lut.get(state.0 as usize).copied().unwrap_or(0);
                let kbits = entry & LUT_KIND_MASK;
                if kbits == 0 || (want_bits != 0 && kbits != want_bits) {
                    continue;
                }
                let h = getter.fluid_height_at(pos);
                let top = y as f64 + h;
                if top < shrunk.min_y {
                    continue;
                }
                height = height.max(top - aabb.min_y);
            }
        }
    }
    (height, height)
}

/// Stuck-in-block speed multiplier for the block at `pos`, if it applies one
/// via `entityInside → makeStuckInBlock` (which also resets fall distance —
/// the caller must reset it when this returns `Some`).
///
/// * Cobweb: `(0.25, 0.05, 0.25)`, `(0.5, 0.25, 0.5)` with Weaving —
///   `WebBlock`. There are no entity exemptions; the Weaving variant
///   requires the mob-effect state, so callers pass `weaving: true` when the
///   entity has it.
/// * Sweet berry bush: `(0.8, 0.75, 0.8)` for living non-fox/non-bee —
///   pass `applies: false` otherwise.
/// * Powder snow: `(0.9, 1.5, 0.9)` for living entities inside the block.
/// * Honey: not a stuck block — sliding is a direct velocity rewrite
///   ([`honey_slide`]); this returns `None` for it.
pub fn stuck_modifiers(state: BlockState, weaving: bool, living_non_exempt: bool) -> Option<Vec3> {
    let blk = state.block();
    let b = &*FLUID_BLOCKS;
    if Some(blk) == b.cobweb || Some(blk) == b.short_dry_grass {
        if weaving {
            Some(Vec3::new(0.5, 0.25, 0.5))
        } else {
            Some(Vec3::new(0.25, 0.05000000074505806, 0.25))
        }
    } else if Some(blk) == b.sweet_berry_bush {
        if living_non_exempt {
            Some(Vec3::new(0.800000011920929, 0.75, 0.800000011920929))
        } else {
            None
        }
    } else if Some(blk) == b.powder_snow {
        if living_non_exempt {
            Some(Vec3::new(0.8999999761581421, 1.5, 0.8999999761581421))
        } else {
            None
        }
    } else {
        None
    }
}

/// Honey-block wall slide, `HoneyBlock.doSlideMovement`: clamps the fall to
/// `-0.05` (after the `0.98` + `0.08` rebase) and scales horizontal speed
/// when falling fast. Returns the replacement velocity, or `None` when the
/// block at `pos` is not honey / the entity stands on ground.
pub fn honey_slide(velocity: Vec3, state: BlockState, on_ground: bool) -> Option<Vec3> {
    if on_ground || Some(state.block()) != FLUID_BLOCKS.honey_block {
        return None;
    }
    // Vanilla `HoneyBlock.getOldDeltaY/getNewDeltaY` with the 0.98/0.08
    // rebase; sliding only when actually falling.
    let old_y = velocity.y / 0.9800000190734863 + 0.08;
    if old_y < -0.13 {
        let f = -0.05 / old_y;
        Some(Vec3::new(
            velocity.x * f,
            (-0.05 - 0.08) * 0.9800000190734863,
            velocity.z * f,
        ))
    } else {
        Some(Vec3::new(
            velocity.x,
            (-0.05 - 0.08) * 0.9800000190734863,
            velocity.z,
        ))
    }
}

/// `Entity.getOnPos(offset)`: supporting-block lookup position for feet at
/// `feet_y` — `floor(feet - offset)` per axis. (Vanilla additionally prefers
/// the tracked `mainSupportingBlockPos` and keeps fence/wall/gate blocks for
/// `offset <= 0.5`; the server supplies the supporting pos when it matters —
/// this helper covers the common no-support case used by friction lookups.)
pub fn on_pos(feet: Vec3, offset: f32) -> BlockPos {
    let x = feet.x.floor() as i32;
    let y = (feet.y - offset as f64).floor() as i32;
    let z = feet.z.floor() as i32;
    BlockPos::new(x, y, z)
}

/// Block friction for ground drag: `getBlockState(getBlockPosBelowThatAffectsMyMovement()).getBlock().getFriction()`.
/// Item entities / XP orbs call this with `offset = 0.999999`; vanilla
/// `Entity.getBlockPosBelowThatAffectsMyMovement` = `getOnPos(0.500001)`.
/// (Default `0.6`; soulsand `0.4`, slime `0.8`, ice `0.98`,
/// blue ice `0.989`, honey `0.8` — all from the extractor table.)
/// `bounceRestitution` of the block under the entity (`Entity.getOnPosLegacy`,
/// `Block`). Stone, ice and grass are 0.0; slime blocks 1.0.
#[inline(always)]
pub fn block_bounce_restitution<G: BlockGetter>(feet: Vec3, getter: &G) -> f64 {
    block_bounce_restitution_dyn(feet, getter)
}

#[inline]
pub fn block_bounce_restitution_dyn(feet: Vec3, getter: &dyn BlockGetter) -> f64 {
    f64::from(getter.block_state(on_pos(feet, 0.2)).physics().bounce_restitution)
}

#[inline(always)]
pub fn block_friction<G: BlockGetter>(feet: Vec3, getter: &G) -> f32 {
    block_friction_dyn(feet, getter)
}

#[inline]
pub fn block_friction_dyn(feet: Vec3, getter: &dyn BlockGetter) -> f32 {
    getter.block_state(on_pos(feet, 0.999_999)).physics().friction
}

/// `Entity.getBlockSpeedFactor`: the factor at the entity's own block unless
/// it is `1.0`, in which case the below block's — except water/bubble
/// columns always use the here-factor.
#[inline(always)]
pub fn block_speed_factor<G: BlockGetter>(feet: Vec3, getter: &G) -> f32 {
    block_speed_factor_dyn(feet, getter)
}

/// Non-generic core of [`block_speed_factor`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn block_speed_factor_dyn(feet: Vec3, getter: &dyn BlockGetter) -> f32 {
    let here_pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    let here = getter.block_state(here_pos);
    let here_f = here.physics().speed_factor;
    let blk = here.block();
    let b = &*FLUID_BLOCKS;
    if Some(blk) == b.water || Some(blk) == b.bubble_column {
        return here_f;
    }
    if here_f == 1.0 {
        getter.block_state(on_pos(feet, 0.500_001)).physics().speed_factor
    } else {
        here_f
    }
}

/// `Entity.getBlockJumpFactor`: here-factor unless `1.0`, else below-factor.
#[inline(always)]
pub fn block_jump_factor<G: BlockGetter>(feet: Vec3, getter: &G) -> f32 {
    block_jump_factor_dyn(feet, getter)
}

/// Non-generic core of [`block_jump_factor`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn block_jump_factor_dyn(feet: Vec3, getter: &dyn BlockGetter) -> f32 {
    let here_pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    let here_f = getter.block_state(here_pos).physics().jump_factor;
    if here_f == 1.0 {
        getter.block_state(on_pos(feet, 0.500_001)).physics().jump_factor
    } else {
        here_f
    }
}


// ---------------------------------------------------------------------------
// `EntityFluidInteraction` (the box scan that tells an entity which fluid it is in, and the currents that push it).
// ---------------------------------------------------------------------------

/// One fluid cell as `FlowingFluid` reads it: the family, `FluidState.getAmount` and whether the flow is falling.
#[derive(Clone, Copy, Debug)]
struct FlowCell {
    kind: FluidKind,
    amount: i32,
    falling: bool,
}

#[inline(always)]
fn flow_cell_from_lut(entry: u8) -> Option<FlowCell> {
    let kind = match entry & LUT_KIND_MASK {
        1 => FluidKind::Water,
        2 => FluidKind::Lava,
        _ => return None,
    };
    let amount = ((entry & LUT_AMOUNT_MASK) >> LUT_AMOUNT_SHIFT) as i32;
    let falling = (entry & LUT_FALLING_BIT) != 0;
    Some(FlowCell { kind, amount, falling })
}

#[inline(always)]
fn flow_cell(state: BlockState) -> Option<FlowCell> {
    flow_cell_from_lut(fluid_lut_entry(state))
}

/// `FlowingFluid.getOwnHeight` (`FlowingFluid`): `amount / 9` as a float.
#[inline]
fn own_height(amount: i32) -> f32 {
    amount as f32 / 9.0
}

/// `FlowingFluid.isSolidFace` (`FlowingFluid`).
fn is_solid_face(getter: &dyn BlockGetter, pos: BlockPos, direction: u8, kind: FluidKind) -> bool {
    let state = getter.block_state(pos);
    if flow_cell(state).is_some_and(|c| c.kind == kind) {
        return false;
    }
    if direction == 1 {
        return true;
    }
    if Some(state.block()) == FLUID_BLOCKS.ice {
        return false;
    }
    state.is_face_sturdy(direction)
}

/// Horizontal neighbours in `Direction.Plane.HORIZONTAL` order (N, E, S, W): the step and the `Direction` ordinal
/// (`Direction`: north 2, south 3, west 4, east 5).
const HORIZONTAL_NEIGHBOURS: [(i32, i32, u8); 4] = [(0, -1, 2), (1, 0, 5), (0, 1, 3), (-1, 0, 4)];

/// `Vec3.normalize` (`Vec3`): the zero vector stays zero below `9.999999747378752E-6`, else each component
/// divides by the length.
fn normalize3(v: (f64, f64, f64)) -> (f64, f64, f64) {
    let len = (v.0 * v.0 + v.1 * v.1 + v.2 * v.2).sqrt();
    if len < 9.999999747378752E-6 {
        (0.0, 0.0, 0.0)
    } else {
        (v.0 / len, v.1 / len, v.2 / len)
    }
}

/// `FlowingFluid.getFlow` (`FlowingFluid`): the unit flow direction of the fluid cell at `pos`, zero when the
/// cell holds no fluid.
#[inline(always)]
pub fn fluid_flow<G: BlockGetter>(getter: &G, pos: BlockPos) -> Vec3 {
    fluid_flow_dyn(getter, pos)
}

/// Non-generic core of [`fluid_flow`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn fluid_flow_dyn(getter: &dyn BlockGetter, pos: BlockPos) -> Vec3 {
    let lut = &*FLUID_LUT;
    let here_entry = lut.get(getter.block_state(pos).0 as usize).copied().unwrap_or(0);
    let Some(here) = flow_cell_from_lut(here_entry) else {
        return Vec3::ZERO;
    };
    let kind = here.kind;
    // `affectsFlow`: an empty neighbour or one of the same fluid family.
    let affects = |c: Option<FlowCell>| c.is_none_or(|c| c.kind == kind);
    let own_here = own_height(here.amount);
    let (mut fx, mut fz) = (0.0f64, 0.0f64);
    for (dx, dz, _) in HORIZONTAL_NEIGHBOURS {
        let n = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
        let n_entry = lut.get(getter.block_state(n).0 as usize).copied().unwrap_or(0);
        let nc = flow_cell_from_lut(n_entry);
        if !affects(nc) {
            continue;
        }
        let mut neighbour_height = nc.map_or(0.0, |c| own_height(c.amount));
        let mut distance = 0.0f32;
        if neighbour_height == 0.0 {
            if (n_entry & LUT_BLOCKS_FLOW_BIT) == 0 {
                let below = BlockPos::new(n.x, n.y - 1, n.z);
                let b_entry = lut.get(getter.block_state(below).0 as usize).copied().unwrap_or(0);
                let bc = flow_cell_from_lut(b_entry);
                if affects(bc) {
                    neighbour_height = bc.map_or(0.0, |c| own_height(c.amount));
                    if neighbour_height > 0.0 {
                        distance = own_here - (neighbour_height - 0.8888889);
                    }
                }
            }
        } else if neighbour_height > 0.0 {
            distance = own_here - neighbour_height;
        }
        if distance != 0.0 {
            fx += dx as f64 * distance as f64;
            fz += dz as f64 * distance as f64;
        }
    }
    let mut flow = (fx, 0.0, fz);
    if here.falling {
        for (dx, dz, dir) in HORIZONTAL_NEIGHBOURS {
            let n = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
            let above = BlockPos::new(n.x, n.y + 1, n.z);
            if is_solid_face(getter, n, dir, kind) || is_solid_face(getter, above, dir, kind) {
                let f = normalize3(flow);
                flow = (f.0, f.1 - 6.0, f.2);
                break;
            }
        }
    }
    let f = normalize3(flow);
    Vec3::new(f.0, f.1, f.2)
}

/// `EntityFluidInteraction.CurrentAccumulator` (`EntityFluidInteraction`) for one fluid tag.
#[derive(Clone, Copy, Debug, Default)]
pub struct FluidCurrent {
    pub height: f64,
    pub sum: Vec3,
    pub count: u32,
}

/// The fluid contact of one entity box: the tracker heights (`getFluidHeight`) and the water and lava currents.
#[derive(Clone, Copy, Debug, Default)]
pub struct FluidContact {
    /// `getFluidHeight(FluidTags.WATER)`: the deepest water surface above the box bottom, `0.0` when untouched.
    pub water_height: f64,
    /// `getFluidHeight(FluidTags.LAVA)`.
    pub lava_height: f64,
    pub water: FluidCurrent,
    pub lava: FluidCurrent,
}

/// `EntityFluidInteraction.update` (`EntityFluidInteraction`) over the box `aabb`. A cell counts when its
/// surface `fluidTop = y + getHeight` is not below the box bottom (`box = getFluidInteractionBox`, the box deflated by
/// `0.001`), so a surface under the box floor does not touch it. Its height is `fluidTop - entityMinY` (the bounding
/// box, not deflated). `track_current` is `!ignoreCurrent`: the entity is pushed by fluid. The loaded-chunk pre-check
/// is not modelled.
#[inline(always)]
pub fn fluid_contact<G: BlockGetter>(getter: &G, aabb: Aabb, track_current: bool) -> FluidContact {
    fluid_contact_dyn(getter, aabb, track_current)
}

/// Non-generic core of [`fluid_contact`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn fluid_contact_dyn(getter: &dyn BlockGetter, aabb: Aabb, track_current: bool) -> FluidContact {
    let mut out = FluidContact::default();
    let shrunk = aabb.deflated(0.001, 0.001, 0.001);
    let x0 = shrunk.min_x.floor() as i32;
    let y0 = shrunk.min_y.floor() as i32;
    let z0 = shrunk.min_z.floor() as i32;
    let x1 = shrunk.max_x.ceil() as i32 - 1;
    let y1 = shrunk.max_y.ceil() as i32 - 1;
    let z1 = shrunk.max_z.ceil() as i32 - 1;
    // `Tracker.height` per fluid type (`minecraft:flowing_water`, `water`, `flowing_lava`, `lava`), indexed by the id.
    let mut type_height = [0.0f64; 5];
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                let Some(cell) = flow_cell(state) else { continue };
                // `fluidState.getHeight(level, pos)` is a float (`FlowingFluid.getHeight`).
                let surface = match flow_cell(getter.block_state(BlockPos::new(x, y + 1, z))) {
                    Some(above) if above.kind == cell.kind => 1.0,
                    _ => own_height(cell.amount) as f64,
                };
                let top = y as f64 + surface;
                if top < shrunk.min_y {
                    continue;
                }
                let fluid_type = usize::from(state.physics().fluid_type);
                let height = top - aabb.min_y;
                type_height[fluid_type] = type_height[fluid_type].max(height);
                let family = match cell.kind {
                    FluidKind::Water => &mut out.water_height,
                    FluidKind::Lava => &mut out.lava_height,
                };
                *family = family.max(height);
                if track_current {
                    let acc = match cell.kind {
                        FluidKind::Water => &mut out.water,
                        FluidKind::Lava => &mut out.lava,
                    };
                    // `current.height = Math.max(tracker.height, current.height)` (`EntityFluidInteraction`).
                    acc.height = acc.height.max(type_height[fluid_type]);
                    let mut flow = fluid_flow_dyn(getter, pos);
                    if acc.height < 0.4 {
                        flow = Vec3::new(flow.x * acc.height, flow.y * acc.height, flow.z * acc.height);
                    }
                    acc.sum = Vec3::new(acc.sum.x + flow.x, acc.sum.y + flow.y, acc.sum.z + flow.z);
                    acc.count += 1;
                }
            }
        }
    }
    out
}

/// `Entity.WATER_FLOW_SCALE` (`Entity`): the water current's push per tick (`applyCurrentTo(WATER, 0.014)`).
pub const WATER_FLOW_SCALE: f64 = 0.014;
/// `Entity.LAVA_FAST_FLOW_SCALE` (`Entity`): the lava current in a fast-lava dimension (the nether,
/// `EnvironmentAttributes.FAST_LAVA`).
pub const LAVA_FAST_FLOW_SCALE: f64 = 0.007;
/// `Entity.LAVA_SLOW_FLOW_SCALE` (`Entity`): the lava current everywhere else.
pub const LAVA_SLOW_FLOW_SCALE: f64 = 0.0023333333333333335;

/// `Entity.updateFluidInteraction`'s currents (`Entity`) for a box that is pushed by fluid: the water
/// current `applyCurrentTo(WATER, 0.014)`, then the lava current `applyCurrentTo(LAVA, scale)` reading the velocity the
/// water push left. Returns the velocity after both. The caller decides whether the entity is pushed at all
/// (`isPushedByFluid`, and for an arrow `!isInGround()` and no block hit this tick: `AbstractArrow.tick` skips
/// `super.tick()` otherwise, `AbstractArrow`).
#[inline(always)]
pub fn entity_current_push<G: BlockGetter>(vel: Vec3, aabb: Aabb, getter: &G, fast_lava: bool) -> Vec3 {
    entity_current_push_dyn(vel, aabb, getter, fast_lava)
}

/// Fused `is_in_water` + `entity_current_push`: performs a single AABB fluid
/// scan when `pushed` is true (returning `(new_vel, in_water)`), or only the
/// early-exiting `is_in_water` check when `!pushed`.
#[inline(always)]
pub fn entity_fluid_push_and_water<G: BlockGetter>(
    vel: Vec3,
    aabb: Aabb,
    getter: &G,
    pushed: bool,
    fast_lava: bool,
) -> (Vec3, bool) {
    entity_fluid_push_and_water_dyn(vel, aabb, getter, pushed, fast_lava)
}

/// Non-generic core of [`entity_fluid_push_and_water`].
#[inline(never)]
pub fn entity_fluid_push_and_water_dyn(
    vel: Vec3,
    aabb: Aabb,
    getter: &dyn BlockGetter,
    pushed: bool,
    fast_lava: bool,
) -> (Vec3, bool) {
    if !pushed {
        return (vel, is_in_water_dyn(aabb, getter));
    }
    let contact = fluid_contact_dyn(getter, aabb, true);
    let in_water = contact.water_height > 0.0;
    let mut v = vel;
    if let Some(i) = current_impulse(&contact.water, v, WATER_FLOW_SCALE) {
        v = Vec3::new(v.x + i.x, v.y + i.y, v.z + i.z);
    }
    let lava_scale = if fast_lava { LAVA_FAST_FLOW_SCALE } else { LAVA_SLOW_FLOW_SCALE };
    if let Some(i) = current_impulse(&contact.lava, v, lava_scale) {
        v = Vec3::new(v.x + i.x, v.y + i.y, v.z + i.z);
    }
    (v, in_water)
}

/// Non-generic core of [`entity_current_push`], compiled once inside `libmc_physics.rlib`.
#[inline(never)]
pub fn entity_current_push_dyn(vel: Vec3, aabb: Aabb, getter: &dyn BlockGetter, fast_lava: bool) -> Vec3 {
    let contact = fluid_contact_dyn(getter, aabb, true);
    let mut v = vel;
    if let Some(i) = current_impulse(&contact.water, v, WATER_FLOW_SCALE) {
        v = Vec3::new(v.x + i.x, v.y + i.y, v.z + i.z);
    }
    let lava_scale = if fast_lava { LAVA_FAST_FLOW_SCALE } else { LAVA_SLOW_FLOW_SCALE };
    if let Some(i) = current_impulse(&contact.lava, v, lava_scale) {
        v = Vec3::new(v.x + i.x, v.y + i.y, v.z + i.z);
    }
    v
}

/// `EntityFluidInteraction.CurrentAccumulator.applyTo` (`EntityFluidInteraction`) for a non-player: the
/// impulse `applyCurrentTo` adds to the velocity, `None` when there is no current or it is below the `1e-5` squared
/// length floor.
pub fn current_impulse(acc: &FluidCurrent, old: Vec3, scale: f64) -> Option<Vec3> {
    if acc.count == 0 || acc.sum.x * acc.sum.x + acc.sum.y * acc.sum.y + acc.sum.z * acc.sum.z < 9.999999747378752E-6 {
        return None;
    }
    let n = normalize3((acc.sum.x, acc.sum.y, acc.sum.z));
    let mut impulse = (n.0 * scale, n.1 * scale, n.2 * scale);
    let min = 0.003;
    let len = (impulse.0 * impulse.0 + impulse.1 * impulse.1 + impulse.2 * impulse.2).sqrt();
    if old.x.abs() < min && old.z.abs() < min && len < 0.0045000000000000005 {
        let n2 = normalize3(impulse);
        impulse = (n2.0 * 0.0045000000000000005, n2.1 * 0.0045000000000000005, n2.2 * 0.0045000000000000005);
    }
    Some(Vec3::new(impulse.0, impulse.1, impulse.2))
}

#[cfg(test)]
mod lut_tests {
    use super::*;

    struct WaterColumn {
        water_y: i32,
        water: BlockState,
    }

    impl BlockGetter for WaterColumn {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if pos.x == 0 && pos.z == 0 && pos.y == self.water_y {
                self.water
            } else {
                BlockState::AIR
            }
        }
    }

    #[test]
    fn eye_in_fluid_and_touches_fluid_match_expected_heights() {
        let water = mc_data::block::Block::from_name("minecraft:water")
            .unwrap()
            .default_state();
        let w = WaterColumn { water_y: 64, water };
        let bb = Aabb::new(-0.3, 64.0, -0.3, 0.3, 65.8, 0.3);
        assert!(touches_fluid(bb, &w, Some(FluidKind::Water)));
        assert!(!touches_fluid(bb, &w, Some(FluidKind::Lava)));
        // Source water height is 8/9 ≈ 0.8888889: eye at 64.5 is in water, eye at 64.95 is above.
        assert!(eye_in_fluid(bb, Vec3::new(0.0, 64.5, 0.0), &w, Some(FluidKind::Water)));
        assert!(!eye_in_fluid(bb, Vec3::new(0.0, 64.95, 0.0), &w, Some(FluidKind::Water)));
        assert!(!eye_in_fluid(bb, Vec3::new(0.0, 64.5, 0.0), &w, Some(FluidKind::Lava)));
        // Exact integer eye Y = 64.0 touches water at y=64 (bottom 64.0..top 64.888).
        assert!(eye_in_fluid(bb, Vec3::new(0.0, 64.0, 0.0), &w, Some(FluidKind::Water)));
    }
}
