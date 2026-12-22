//! `BellBlock` (`BellBlock`).
//!
//! Modelled:
//! - `getStateForPlacement`: a click on the top face hangs the bell
//!   from the ceiling, any other face makes it a floor bell when the face is
//!   horizontal, or a single/double wall bell when both wall neighbours are
//!   sturdy; `FACING` is the placer's horizontal direction;
//! - `useWithoutItem` → `onHit` → `isProperHit`
//!   : the click must land under the bell body (`clickY <= 0.8124`)
//!   and, for floor bells, along the facing axis; for wall bells across it; a
//!   ceiling bell accepts any side;
//! - `attemptToRing`: `block.bell.use` at volume 2, the villagers'
//!   `HeardBellTime` memory (the existing `villagers::ring_bell`) and the
//!   `BLOCK_CHANGE` game event;
//! - `onProjectileHit`: a projectile rings it as its owner;
//! - `neighborChanged`: a redstone signal toggles `POWERED` and rings
//!   the bell on the rising edge.
//!
//! Documented omission: `BellBlockEntity`'s ring animation state
//! (`ringingTicks`/`ticks`/`clickDirection`, `BellBlockEntity`) is
//! client-facing (`levelEvent`/`blockEvent` 1 drives the shake); the server
//! effects above are what players hear and the villagers remember.
//!
//! The resonation timeline runs on scheduled bell ticks (host-returned —
//! the glow and the villagers' `HEARD_BELL_TIME` write need the entity
//! store): the heard-bell write fires one tick after the ring (the block
//! entity's first tick) and the raider glow
//! [`RESONATION_DELAY_TICKS`] ticks after it. Scheduled ticks deduplicate
//! on `(pos, block)`, so a redstone ring arms only the +1 tick and the
//! host cascades the resonation end from its firing (see
//! [`STAGE_HEARD_PENDING`]); the pending-tick guard keeps repeated rings
//! from stacking resonations.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::access::{LevelAccess, ShapeContext};
use crate::game_event::{GameEvent, GameEventCtx};
use crate::blocks::{dir, prop, set, sturdy};
use crate::state::World;

/// Ticks from a ring to its resonation end — 5 ticks of shaking, then 40
/// ticks of resonating before `makeRaidersGlow` (`BellBlockEntity`).
pub const RESONATION_DELAY_TICKS: i32 = 45;

/// Ticks from a ring to the villagers' `HEARD_BELL_TIME` write — the block
/// entity's first tick after the hit (`BellBlockEntity`).
pub const HEARD_BELL_DELAY_TICKS: i32 = 1;

/// `TickPriority.NORMAL`.
const NORMAL_PRIORITY: i32 = 0;

/// No bell tick is armed, or its stage was never stamped.
pub const STAGE_IDLE: i32 = 0;
/// The pending bell tick is the one-tick-out heard-bell write; its firing
/// writes the villagers' memory and cascades the resonation end.
pub const STAGE_HEARD_PENDING: i32 = 1;
/// The pending bell tick is the resonation end (raider glow).
pub const STAGE_RESONATING: i32 = 2;
/// The resonation end fired in the scheduled-tick phase and the raider
/// glow is queued post-entity (`PostEntityHook::BellGlow`): scheduled
/// ticks run before `ENTITIES`, but vanilla applies the glow from the
/// bell block entity, which ticks after entities — applying it in the
/// scheduled phase would decrement the fresh 60-tick effect on its
/// application tick (present for 59 post-tick boundaries, not 60).
/// The host drain clears this back to [`STAGE_IDLE`] as it glows.
pub const STAGE_GLOW_PENDING: i32 = 3;

/// Block-entity key carrying the bell stage. Scheduled ticks deduplicate
/// on `(pos, block)`, so one ring can hold only one pending tick: the
/// stage on the bell's own block entity is what tells the host which
/// half of the timeline the firing tick represents.
const STAGE_KEY: &str = "beichen_bell_stage";

/// The bell stage stored at `pos` ([`STAGE_IDLE`] when never stamped).
pub fn bell_stage_in(world: &World, pos: BlockPos) -> i32 {
    world
        .block_entity(pos)
        .and_then(|be| be.get_int(STAGE_KEY))
        .unwrap_or(STAGE_IDLE)
}

/// Stamp the bell stage at `pos` on its block-entity compound, creating
/// the skeleton compound (id/x/y/z) when the bell has none yet. Mirrors
/// the crafter's `triggered` slot write (`set_crafter_triggered`).
pub fn set_bell_stage_in(world: &mut World, pos: BlockPos, block: Block, stage: i32) {
    let mut be = world.block_entity(pos).cloned().unwrap_or_else(|| {
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", block.block_entity_type().unwrap_or("minecraft:bell"));
        tag.put_int("x", pos.x);
        tag.put_int("y", pos.y);
        tag.put_int("z", pos.z);
        tag
    });
    be.put_int(STAGE_KEY, stage);
    world.set_block_entity(pos, be);
}

/// `BellBlock`'s horizontal `facing` (`HorizontalDirectionalBlock.FACING`).
pub fn facing(state: BlockState) -> &'static str {
    prop(state, "facing").unwrap_or("north")
}

/// `BellBlock.ATTACHMENT` (`BellAttachType`): `floor`, `ceiling`,
/// `single_wall`, `double_wall`.
pub fn attachment(state: BlockState) -> &'static str {
    prop(state, "attachment").unwrap_or("floor")
}

/// The axis a bell was clicked on: `0` = Y, `1` = Z, `2` = X (the
/// `Direction.Axis` ordinals vanilla compares).
fn axis_of(dir: u8) -> u8 {
    match crate::blocks::dir::axis(dir) {
        "y" => 0,
        "z" => 1,
        _ => 2,
    }
}

/// `BellBlock.isProperHit`: `clickedDirection.getAxis() != Y &&
/// clickY <= 0.8123999834060669`, and the horizontal axis rule per attachment.
pub fn is_proper_hit(state: BlockState, clicked_dir: u8, click_y: f64) -> bool {
    if axis_of(clicked_dir) == 0 || click_y > 0.8123999834060669 {
        return false;
    }
    let clicked_axis = axis_of(clicked_dir);
    let facing_axis = match facing(state) {
        "north" | "south" => 1,
        _ => 2,
    };
    match attachment(state) {
        "floor" => facing_axis == clicked_axis,
        "single_wall" | "double_wall" => facing_axis != clicked_axis,
        "ceiling" => true,
        _ => false,
    }
}

/// `BellBlock.getStateForPlacement`: the attachment from the
/// clicked face and the neighbouring walls, `FACING` = the placer's horizontal
/// direction (`getHorizontalDirection`, not the opposite). `None` when nothing
/// supports the bell.
pub fn placement_state(
    server: &impl ShapeContext,
    me: BlockState,
    pos: BlockPos,
    clicked_face: u8,
    yaw: f32,
) -> Option<BlockState> {
    let facing = crate::blocks::dir::name(crate::blocks::dir::from_yaw(f64::from(yaw)));
    let st = set(set(me, "facing", facing), "powered", "false");
    if crate::blocks::dir::axis(clicked_face) == "y" {
        let attach = if clicked_face == crate::blocks::dir::DOWN { "ceiling" } else { "floor" };
        let st = set(st, "attachment", attach);
        return can_survive(server, st, pos).then_some(st);
    }
    // Wall bell: both wall neighbours sturdy → DOUBLE_WALL.
    let (a, b) = match crate::blocks::dir::axis(clicked_face) {
        "x" => (crate::blocks::dir::WEST, crate::blocks::dir::EAST),
        _ => (crate::blocks::dir::NORTH, crate::blocks::dir::SOUTH),
    };
    let sturdy_at = |d: u8| {
        let n = crate::blocks::connect::offset(pos, d);
        sturdy(server, n, crate::blocks::dir::opposite(d))
    };
    if sturdy_at(a) && sturdy_at(b) {
        return Some(set(st, "attachment", "double_wall"));
    }
    if sturdy_at(a) || sturdy_at(b) {
        let wall = if sturdy_at(a) { a } else { b };
        // FACING points INTO the supporting wall (`canSurvive`'s support sits
        // at `relative(pos, FACING)`), not away from it: the oracle places a
        // single-wall bell facing its bedrock neighbour, `facing=north`.
        return Some(set(
            set(st, "attachment", "single_wall"),
            "facing",
            crate::blocks::dir::name(wall),
        ));
    }
    // No sturdy wall on the clicked axis: the bell tries its ceiling
    // attachment, then the floor (the oracle hangs this bell from the
    // glazed terracotta above the cell east of the clicked stairs).
    let ceiling = set(st, "attachment", "ceiling");
    if can_survive(server, ceiling, pos) {
        return Some(ceiling);
    }
    let floor = set(st, "attachment", "floor");
    if can_survive(server, floor, pos) {
        return Some(floor);
    }
    None
}

/// `BellBlock.updateShape` (`BellBlock`): the attachment drops to air when its connected side loses support
/// (not a double wall), and a wall bell flips between single and double wall as its side neighbours change.
pub fn update_shape(
    server: &impl ShapeContext,
    state: BlockState,
    pos: BlockPos,
    d: u8,
    neighbor_pos: BlockPos,
    _neighbor_state: BlockState,
) -> BlockState {
    let attachment = attachment(state);
    let face = dir::from_name(facing(state)).unwrap_or(dir::NORTH);
    // `getConnectedDirection(state).getOpposite()`: DOWN for a floor bell, UP for a ceiling bell, FACING for a wall.
    let connected = match attachment {
        "floor" => dir::DOWN,
        "ceiling" => dir::UP,
        _ => face,
    };
    if connected == d && !can_survive(server, state, pos) && attachment != "double_wall" {
        return BlockState::AIR;
    }
    if axis_of(d) == axis_of(face) {
        if attachment == "double_wall" && !sturdy(server, neighbor_pos, d) {
            return set(set(state, "attachment", "single_wall"), "facing", dir::name(dir::opposite(d)));
        }
        if attachment == "single_wall" && dir::opposite(connected) == d && sturdy(server, neighbor_pos, face) {
            return set(state, "attachment", "double_wall");
        }
    }
    state
}

/// `BellBlock.canSurvive`: the attachment's support rule.
pub fn can_survive(server: &impl ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    match attachment(state) {
        "ceiling" => {
            // `Block.canSupportCenter(level, pos.above(), DOWN)` (`BellBlock`).
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            crate::blocks::can_support_center(server, above, dir::DOWN)
        }
        "floor" => {
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            sturdy(server, below, dir::UP)
        }
        // `FaceAttachedHorizontalDirectionalBlock.canAttach(level, pos, FACING)`: the wall sits at FACING.
        "single_wall" | "double_wall" => {
            let face = dir::from_name(facing(state)).unwrap_or(dir::NORTH);
            sturdy(server, crate::neighbor::relative(pos, face), dir::opposite(face))
        }
        _ => false,
    }
}

/// `BellBlock.neighborChanged` (`BellBlock`): `hasNeighborSignal` toggles `POWERED`; the rising edge rings
/// the bell first (`attemptToRing(level, pos, null)`), then the state is written at flag 3 (`setBlockAndUpdate`).
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = crate::blocks::redstone::has_neighbor_signal(&*server, pos);
    let (next, ring) = powered_by_signal(state, signal);
    if next == state {
        return;
    }
    if ring {
        attempt_to_ring(server, pos, state);
        schedule_resonance(server, pos, state);
    }
    server.set_block(pos, next, 3);
}

/// Arm the delayed half of a redstone ring on a scheduled bell tick.
/// `LevelTicks` deduplicates on `(pos, block)`, so the heard-bell write
/// (+1) and the resonation end (+45) cannot both be pending: arm only
/// the +1 tick, stamped [`STAGE_HEARD_PENDING`] on the bell's block
/// entity, and the host's +1 firing writes the villagers' memory and
/// cascades the resonation end the remaining
/// [`RESONATION_DELAY_TICKS`] − [`HEARD_BELL_DELAY_TICKS`] ticks, keeping
/// the single +45 deadline. A tick already pending (a resonation in
/// flight) keeps its stage and deadline — repeated rings do not stack
/// resonations.
fn schedule_resonance(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let block = state.block();
    if server.has_scheduled_block_tick(pos, block) {
        return;
    }
    set_bell_stage_in(server.world_mut(), pos, block, STAGE_HEARD_PENDING);
    server.schedule_block_tick(pos, block, HEARD_BELL_DELAY_TICKS, NORMAL_PRIORITY);
}

/// `BellBlock.attemptToRing` with a null direction (`BellBlock`): the direction is `FACING`;
/// `BellBlockEntity.onHit` queues block event 1 with the direction's 3D data value (`BellBlockEntity`);
/// `playSound(BELL_BLOCK, BLOCKS, 2, 1)`; the `BLOCK_CHANGE` game event with no source entity. The villagers'
/// `HeardBellTime` memory is host state (`villagers::ring_bell`) and is not run from the world layer.
fn attempt_to_ring(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let direction = facing(state);
    let direction = crate::blocks::dir::from_name(direction).unwrap_or(crate::blocks::dir::NORTH);
    server.queue_block_event(pos, 1, direction, state.block());
    server.broadcast_sound_at(pos, "minecraft:block.bell.use", 2.0, 1.0);
    server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of_source(None));
}

/// `BellBlock.neighborChanged`: a signal toggles `POWERED`. Returns the new state
/// and whether the bell should ring on the rising edge.
pub fn powered_by_signal(state: BlockState, signal: bool) -> (BlockState, bool) {
    if signal == (prop(state, "powered") == Some("true")) {
        return (state, false);
    }
    (set(state, "powered", if signal { "true" } else { "false" }), signal)
}
