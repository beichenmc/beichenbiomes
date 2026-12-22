//! `SnifferEggBlock` — `SnifferEggBlock`.
//!
//! `onPlace` arms the hatch timer: `hatchBoost(level, pos)` (the block
//! below is in `#sniffer_egg_hatch_boost`) picks
//! `BOOSTED_HATCH_TIME_TICKS` 12000 over `REGULAR_HATCH_TIME_TICKS` 24000,
//! and the tick lands at `hatchTime / 3 + random.nextInt(300)`; the boosted
//! case also fires level event 3009 (`PARTICLES_EGG_CRACK`,
//! `LevelEvent`).
//!
//! `tick`: below `MAX_HATCH_LEVEL` 2 the egg cracks (`HATCH + 1`, flag
//! 2, `block.sniffer_egg.crack` at volume 0.7 and pitch
//! `0.9 + random.nextFloat() * 0.2`) and re-arms itself with the same
//! `hatchTime / 3 + random.nextInt(300)` delay; at level 2 it hatches —
//! `block.sniffer_egg.hatch`, `destroyBlock(pos, false)` and a baby sniffer
//! at the cell centre.
//!
//! `BLOCK_PLACE` (`onPlace`) fires here on every write, on top of the
//! placement path's own event (`BlockItem.place`, `BlockItem`) — see
//! `on_place`.

use super::{prop, schedule_tick, set};
use crate::access::LevelAccess;
use mc_data::math::BlockPos;

/// `SnifferEggBlock.MAX_HATCH_LEVEL` (`SnifferEggBlock`).
pub const MAX_HATCH_LEVEL: i32 = 2;
/// `SnifferEggBlock.REGULAR_HATCH_TIME_TICKS`.
pub const REGULAR_HATCH_TIME_TICKS: i32 = 24000;
/// `SnifferEggBlock.BOOSTED_HATCH_TIME_TICKS`.
pub const BOOSTED_HATCH_TIME_TICKS: i32 = 12000;
/// `SnifferEggBlock.RANDOM_HATCH_OFFSET_TICKS`.
pub const RANDOM_HATCH_OFFSET_TICKS: i32 = 300;
/// `LevelEvent.PARTICLES_EGG_CRACK` (`LevelEvent`), the
/// `levelEvent(3009, pos, 0)` of a boosted placement.
const PARTICLES_EGG_CRACK: i32 = 3009;

/// `SnifferEggBlock.getHatchLevel`.
pub fn hatch_level(state: mc_data::block::BlockState) -> i32 {
    prop(state, "hatch").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0)
}

/// `SnifferEggBlock.isReadyToHatch`.
pub fn is_ready_to_hatch(state: mc_data::block::BlockState) -> bool {
    hatch_level(state) == MAX_HATCH_LEVEL
}

/// `SnifferEggBlock.hatchBoost`: the block below is in
/// `minecraft:sniffer_egg_hatch_boost` (`moss_block`).
pub fn hatch_boost(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    mc_data::tags::block_contains("minecraft:sniffer_egg_hatch_boost", server.get_block(below).block().0)
}

/// The hatch period for this egg (`SnifferEggBlock.onPlace`): boosted over
/// regular.
pub fn hatch_time(server: &impl crate::access::ShapeContext, pos: BlockPos) -> i32 {
    if hatch_boost(server, pos) {
        BOOSTED_HATCH_TIME_TICKS
    } else {
        REGULAR_HATCH_TIME_TICKS
    }
}

/// The delay every arm of the egg's timer uses: `hatchTime / 3 +
/// level.getRandom().nextInt(300)`.
fn next_delay(server: &mut impl LevelAccess, hatch: i32) -> i32 {
    hatch / 3 + server.world_ticks_mut().random.next_int_bound(RANDOM_HATCH_OFFSET_TICKS)
}

/// `SnifferEggBlock.onPlace`.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: mc_data::block::BlockState) {
    // Vanilla `SnifferEggBlock.onPlace` fires `BLOCK_PLACE` on every
    // write, on top of the placement path's own event — the place oracle
    // shows the egg emitting the event twice. Every write reaches this
    // hook (`on_state_replaced`), command writes included.
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_PLACE,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(state)),
    );
    let boosted = hatch_boost(server, pos);
    if boosted {
        // `level.levelEvent(3009, pos, 0)` — the crack particles.
        server.broadcast_level_event_at(PARTICLES_EGG_CRACK, pos, 0);
    }
    let hatch = if boosted { BOOSTED_HATCH_TIME_TICKS } else { REGULAR_HATCH_TIME_TICKS };
    let delay = next_delay(server, hatch);
    schedule_tick(server, pos, state.block(), delay);
}

/// `SnifferEggBlock.tick`: crack one hatch level, or hatch the egg
/// into a baby sniffer.
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: mc_data::block::BlockState) {
    // `0.9F + random.nextFloat() * 0.2F` — `Level.getRandom()`.
    let pitch = 0.9 + server.world_ticks_mut().random.next_float() * 0.2;
    if !is_ready_to_hatch(state) {
        server.broadcast_sound_at(pos, "minecraft:block.sniffer_egg.crack", 0.7, pitch);
        // `setBlock(pos, state.setValue(HATCH, level + 1), 2)` — flag 2 only,
        // and `LevelChunk.setBlockState` still runs `onPlace` for it (only
        // flag 512 skips that), which re-arms the next crack
        // (`SnifferEggBlock`). The `hatchTime / 3 + rand(300)` ladder
        // is therefore the `onPlace` schedule, not a `tick` one.
        let next = set(state, "hatch", &(hatch_level(state) + 1).to_string());
        server.set_block(pos, next, 2);
        return;
    }
    server.broadcast_sound_at(pos, "minecraft:block.sniffer_egg.hatch", 0.7, pitch);
    // `level.destroyBlock(pos, false)` — no drops.
    server.destroy_block(pos, false, None);
    // `EntityTypes.SNIFFER.create(level, EntitySpawnReason.BREEDING)` +
    // `setBaby(true)` + `snapTo(atCenterOf(pos), wrapDegrees(random * 360), 0)`.
    let yaw = wrap_degrees(server.world_ticks_mut().random.next_float() * 360.0);
    server.push_spawn_request(crate::spawn::EntitySpawnRequest::SnifferHatch { pos, yaw });
}

/// `Mth.wrapDegrees` for the hatch yaw (`SnifferEggBlock`).
fn wrap_degrees(mut angle: f32) -> f32 {
    angle %= 360.0;
    if angle >= 180.0 {
        angle -= 360.0;
    }
    if angle < -180.0 {
        angle += 360.0;
    }
    angle
}
