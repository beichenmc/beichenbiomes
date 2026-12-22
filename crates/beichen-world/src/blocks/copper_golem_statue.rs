//! `CopperGolemStatueBlock` (`CopperGolemStatueBlock`) and its weathering
//! family `WeatheringCopperGolemStatueBlock`: the eight statue blocks.
//!
//! Block side, modelled here:
//! - placement faces the placer (`CopperGolemStatueBlock.getStateForPlacement`,
//!   `FacingOpposite` in `blocks/mod.rs`) and waterlogs from the
//!   replaced fluid;
//! - `updateShape`: a waterlogged statue reschedules its water
//!   tick, the shape is otherwise unchanged;
//! - the `copper_golem_pose` property (`CopperGolemStatueBlock.Pose`) and
//!   its click cycle (`Pose.getNextPose`, wrapping after `STAR`);
//! - oxidation is the copper-family step in `misc::weathering_random_tick`
//!   (`WeatheringCopperGolemStatueBlock.randomTick`), which keeps the
//!   pose and facing through `place::with_properties_of`; the block entity
//!   survives the change through the chunk rule
//!   (`shouldChangedStateKeepBlockEntity`, in `crates/world/src/chunk.rs`).
//!
//! The click interactions (`useItemOn`), the axe removal back into a
//! golem (`CopperGolemStatueBlockEntity.removeStatue`) and
//! `CopperGolem.turnToStatue` run on the server side
//! (`gameplay/copper_golem_statue.rs`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::ShapeContext;
use crate::blocks::{prop, set};
use crate::fluid::FluidKind;

/// `CopperGolemStatueBlock.Pose` in ordinal order (`STANDING`, `SITTING`,
/// `RUNNING`, `STAR`); the serialized names are the property values.
pub const POSES: [&str; 4] = ["standing", "sitting", "running", "star"];

/// The block name of a statue (`minecraft:*copper_golem_statue`, waxed or not).
pub fn is_statue(name: &str) -> bool {
    name.strip_prefix("minecraft:").unwrap_or(name).ends_with("copper_golem_statue")
}

/// `WeatheringCopperGolemStatueBlock` — the unwaxed statues (the four
/// `WeatheringCopper` stages). The waxed rows are plain `CopperGolemStatueBlock`.
pub fn is_weathering(name: &str) -> bool {
    is_statue(name) && !name.contains("waxed_")
}

/// `CopperGolemStatueBlock.Pose.getNextPose` (`BY_ID.apply(ordinal + 1)`, with
/// `ZERO` out of bounds): the cycle wraps from `STAR` to `STANDING`.
pub fn next_pose(pose: &str) -> &'static str {
    let i = POSES.iter().position(|p| *p == pose).unwrap_or(0);
    POSES[(i + 1) % POSES.len()]
}

/// The `copper_golem_pose` property of a statue state (`STANDING` when absent).
pub fn pose_of(state: BlockState) -> &'static str {
    let pose = prop(state, "copper_golem_pose").unwrap_or("standing");
    POSES.iter().find(|p| **p == pose).copied().unwrap_or("standing")
}

/// `state.setValue(POSE, pose)`.
pub fn with_pose(state: BlockState, pose: &str) -> BlockState {
    set(state, "copper_golem_pose", pose)
}

/// The yaw a statue faces (`Direction.toYRot` of its `FACING`: south 0, west 90,
/// north 180, east 270), used for the golem it turns back into.
pub fn facing_yaw(state: BlockState) -> f32 {
    match prop(state, "facing") {
        Some("west") => 90.0,
        Some("north") => 180.0,
        Some("east") => 270.0,
        _ => 0.0,
    }
}

/// `CopperGolemStatueBlock.updateShape`: a waterlogged statue
/// reschedules its water tick; the state is unchanged.
pub fn update_shape(server: &mut impl ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), FluidKind::WATER);
        server.schedule_fluid_tick(pos, FluidKind::WATER, delay);
    }
    state
}
