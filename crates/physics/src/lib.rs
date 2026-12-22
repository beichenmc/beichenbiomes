//! `mc-physics` — vanilla 26.1.2 movement/collision ported as pure functions.
//!
//! All behavior is ported from the reference vanilla server
//! (`vanilla-reference`, `...` — cited per module) and operates over
//! a [`BlockGetter`] trait so the server can back it with loaded chunks.
//!
//! Hot paths are allocation-free: shapes are borrowed slices from `mc-data`,
//! iteration is by reference, no `Vec` buffering on the per-axis path. The
//! step-up candidate list uses a fixed `[f32; 64]` stack buffer.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

pub mod aabb;
pub mod clip;
pub mod collide;
pub mod fluid;
pub mod free_space;
pub mod glide;
pub mod kinematics;
pub mod projectile;
pub mod restitution;
pub mod traverse;

pub use aabb::AabbExt;
pub use restitution::{BounceInput, MoveCollisions, block_bounciness, restitute_movement_after_collisions};
pub use clip::{
    BlockHit, BorderBox, FluidMode, InvertedClampRange, ShapeMode, clamp_checked, clip_blocks,
    clip_including_border,
};
pub use collide::{CollisionFlags, EntityCtx, box_collides, collides_with_anything_new, collide, find_supporting_block};
pub use glide::{fall_flying_collision_damage, horizontal_distance, update_fall_flying_movement};
pub use fluid::{
    block_friction, block_jump_factor, block_speed_factor, eye_in_fluid, fluid_height,
    honey_slide, is_in_lava, is_in_water, on_pos, stuck_modifiers, FluidKind,
};
pub use kinematics::{arrow_tail_velocity, compute_modified_friction, entity_move, friction_influenced_speed, step_flying, step_item_lane, step_item_lane_recording, step_item_push_out, step_living, step_living_full, step_living_with, step_self_move, step_travel_in_lava, step_travel_in_water, travel_tail_delta, EntityMove, Kinematics, StepKind, StepResult, step_minecart_off_rail, step_move, step_raycast};
pub use projectile::{entity_hit, spawn_margin};
pub use traverse::{
    between_corners_in_direction, between_closed, collided_along_vector,
    collided_with_fluid, collided_with_shape_moving_from, for_each_block_intersected_between,
};

/// Vanilla `Shapes.EPSILON` / `AABB.EPSILON` = `1.0E-7`.
/// (`Shapes`,
/// `AABB`.)
pub const EPS: f64 = 1e-7;

/// Vanilla `(double)1e-5F` = `9.999999747378752E-6`, used by `Mth.equal` and
/// the grounded step-up shrink in `Entity.collide`.
/// (`Entity`.)
pub const STEP_EPS: f64 = 9.999999747378752E-6;

/// Block access for physics queries.
///
/// Vanilla `CollisionGetter` + `BlockGetter`
/// combined. The server implements this over loaded chunks.
///
/// Unloaded chunks: vanilla `Level.getBlockState` reads missing sections as
/// air, but entity movement treats missing chunks as solid — `BlockCollisions`
/// yields nothing for a `null` chunk getter and callers guard with
/// `hasChunkAt`/`noCollision` so entities never move into unloaded space.
/// Implementations MUST therefore either back this with a fully-loaded region
/// (plus a solid wall / closed border at the edge) or return a full solid
/// block for unloaded positions; returning air for unloaded chunks lets
/// entities fall through the world. Pure raycasts and fluid queries may
/// return air.
pub trait BlockGetter {

    /// Fluid surface height (0.0–1.0) of the fluid at `pos`, vanilla
    /// `FlowingFluid.getHeight`: `1.0` when the same fluid family sits
    /// directly above (`WaterFluid.isSame` covers source + flowing, likewise
    /// lava), otherwise `amount / 9` (the extractor's `FluidState.getAmount`;
    /// sources report `8`, i.e. `8/9`). Zero when no fluid.
    fn fluid_height_at(&self, pos: BlockPos) -> f64 {
        let st = self.block_state(pos);
        let phys = st.physics();
        if !phys.has_fluid {
            return 0.0;
        }
        let above = self.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z));
        let aphys = above.physics();
        if aphys.has_fluid && same_fluid_family(aphys.fluid_type, phys.fluid_type) {
            return 1.0;
        }
        (phys.fluid_amount as f32 / 9.0) as f64
    }
    fn block_state(&self, pos: BlockPos) -> BlockState;
    /// The world border of the level this getter reads (`Level.getWorldBorder`). A projectile clip
    /// ([`clip_including_border`]) stops at it. `None` (the default): the host has no border.
    fn world_border(&self) -> Option<BorderBox> {
        None
    }
    /// The world border as an entity collision shape (`WorldBorder.getCollisionShape`, added by
    /// `Entity.collectCollidersIgnoringWorldBorder` when `isInsideCloseToBorder`, `Entity`). [`collide`]
    /// adds it to the sweep, so a move stops at the wall like against a block. `None` (the default): no border shape.
    fn collision_border(&self) -> Option<BorderBox> {
        None
    }
    /// `MovingPistonBlock.getCollisionShape` (`MovingPistonBlock`):
    /// the boxes of the moving-piston block entity at `pos`, in block-local
    /// space. `None` when the host has no such entity; vanilla then reports an
    /// empty shape, so the default does too.
    fn moving_piston_shapes(&self, _pos: BlockPos) -> Option<Vec<mc_data::math::Aabb>> {
        None
    }

    /// Fast-path hint: `false` when the host has zero active moving pistons,
    /// allowing `BlockCollisions` to skip `shell == 2` edge voxels before calling
    /// [`Self::block_state`].
    #[inline]
    fn has_moving_pistons(&self) -> bool {
        true
    }

}

impl<G: BlockGetter + ?Sized> BlockGetter for &G {
    #[inline]
    fn fluid_height_at(&self, pos: BlockPos) -> f64 {
        (**self).fluid_height_at(pos)
    }
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        (**self).block_state(pos)
    }
    #[inline]
    fn world_border(&self) -> Option<BorderBox> {
        (**self).world_border()
    }
    #[inline]
    fn collision_border(&self) -> Option<BorderBox> {
        (**self).collision_border()
    }
    #[inline]
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<mc_data::math::Aabb>> {
        (**self).moving_piston_shapes(pos)
    }
    #[inline]
    fn has_moving_pistons(&self) -> bool {
        (**self).has_moving_pistons()
    }
}

/// `Direction` face, `Direction.values()` ordinals
/// (down=0, up=1, north=2, south=3, west=4, east=5).
/// Vanilla `Direction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Face {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

impl Face {
    #[inline]
    pub const fn ordinal(self) -> u8 {
        self as u8
    }

    /// Unit step along this face's axis.
    #[inline]
    pub const fn step(self) -> (i32, i32, i32) {
        match self {
            Face::Down => (0, -1, 0),
            Face::Up => (0, 1, 0),
            Face::North => (0, 0, -1),
            Face::South => (0, 0, 1),
            Face::West => (-1, 0, 0),
            Face::East => (1, 0, 0),
        }
    }

    #[inline]
    pub const fn opposite(self) -> Face {
        match self {
            Face::Down => Face::Up,
            Face::Up => Face::Down,
            Face::North => Face::South,
            Face::South => Face::North,
            Face::West => Face::East,
            Face::East => Face::West,
        }
    }

    /// Vanilla `Direction.getApproximateNearest`: max-dot axis over all six
    /// directions with strict `>` and initial `NORTH`/`Double.MIN_VALUE`
    /// (keeps `North` on ties / zero vectors).
    /// `Direction`.
    pub fn approximate_nearest(d: Vec3) -> Face {
        let mut best = Face::North;
        let mut best_dot = f64::MIN_POSITIVE;
        const ORDER: [Face; 6] = [
            Face::Down,
            Face::Up,
            Face::North,
            Face::South,
            Face::West,
            Face::East,
        ];
        for f in ORDER {
            let (sx, sy, sz) = f.step();
            let dot = d.x * sx as f64 + d.y * sy as f64 + d.z * sz as f64;
            if dot > best_dot {
                best_dot = dot;
                best = f;
            }
        }
        best
    }
}

/// Same fluid family (`WaterFluid.isSame` / lava equivalent).
/// 26.4 `minecraft:fluid` protocol ids: 0 = empty, 1 = water, 2 = lava
/// (`flowing_water` / `flowing_lava` were removed in 26.4).
#[inline]
pub fn same_fluid_family(a: u16, b: u16) -> bool {
    a != 0 && a == b
}

/// Minimal [`BlockGetter`] over a closure — handy for tests and callers that
/// already hold a state-lookup function.
pub struct FnGetter<F>(pub F);

impl<F: Fn(BlockPos) -> BlockState> BlockGetter for FnGetter<F> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        (self.0)(pos)
    }
}

/// Block getter that returns air everywhere (void world / unit tests).
pub struct EmptyGetter;

impl BlockGetter for EmptyGetter {
    #[inline]
    fn block_state(&self, _pos: BlockPos) -> BlockState {
        BlockState::AIR
    }
}

/// Scratch-table [`BlockGetter`] used by unit tests: a small explicit map of
/// positions, everything else air.
#[cfg(test)]
pub(crate) struct MapGetter {
    pub(crate) entries: Vec<(BlockPos, BlockState)>,
}

#[cfg(test)]
impl BlockGetter for MapGetter {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.entries
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, s)| *s)
            .unwrap_or(BlockState::AIR)
    }
}

/// Build a unit-test getter from `(x, y, z, "minecraft:name", &[props])`.
#[cfg(test)]
pub(crate) fn test_getter(blocks: &[(i32, i32, i32, &str, &[(&str, &str)])]) -> MapGetter {
    MapGetter {
        entries: blocks
            .iter()
            .map(|(x, y, z, name, props)| {
                let st = mc_data::block::state_from_name_and_props(name, props)
                    .unwrap_or_else(|| panic!("unknown block/prop {name} {props:?}"));
                (BlockPos::new(*x, *y, *z), st)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests;
