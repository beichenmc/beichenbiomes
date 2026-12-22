//! Sculk shrieker — port of `SculkShriekerBlock`
//! and `block/entity/SculkShriekerBlockEntity` (26.2).
//!
//! Runtime state lives in [`World::sculk_shriekers`] (the beehive convention)
//! and persists through the chunk's stored BE compound (`warning_level` +
//! `listener`, `SculkShriekerBlockEntity`). The listener follows
//! `VibrationUser` (`SculkShriekerBlockEntity`): radius 8,
//! `#minecraft:shrieker_can_listen` (which is `SCULK_SENSOR_TENDRILS_CLICKING`,
//! `GameEventTagsProvider`), accepted only while not shrieking and
//! only when the source entity is a player (`tryGetPlayer`).
//!
//! The shriek itself (`shriek`, : SHRIEKING=true with flag 2, a
//! 90-tick schedule, level event 3007, `gameEvent(SHRIEK)` with the player
//! as context) and the end-of-shriek reset (`SculkShriekerBlock.tick`,
//! ) are ported.
//!
//! NOT ported (documented gaps):
//! - The vibration particle and the `setChanged` persistence (BE state
//!   persists at chunk unload, the beehive convention).
//!
//! `stepOn`'s `tryShriek` (`SculkShriekerBlock`) IS ported — in the
//! shared step-on table (`blocks::step_on`).

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use crate::game_event::{
    DeliveryMode, GameEvent, GameEventCtx, Listener, ListenerTarget, PositionSource, SourceFlags,
};
use crate::state::World;
use crate::update::flags;
use crate::vibration::{self, User, VibrationData};

/// `SculkShriekerBlock` registry name.
pub const SHRIEKER: &str = "minecraft:sculk_shrieker";
/// `SculkShriekerBlockEntity.SHRIEKING_TICKS` (... the `scheduleTick(pos, 90)`).
pub const SHRIEKING_TICKS: i32 = 90;
/// `VibrationUser.LISTENER_RADIUS` (`SculkShriekerBlockEntity`).
pub const LISTENER_RADIUS: i32 = 8;
/// The `level.levelEvent(3007, pos, 0)` shriek event (`SculkShriekerBlockEntity`).
pub const SHRIEK_LEVEL_EVENT: i32 = 3007;

/// Whether `name` is a sculk shrieker block.
pub fn is_shrieker(name: &str) -> bool {
    name == SHRIEKER
}

fn shrieking(state: BlockState) -> bool {
    state.property("shrieking") == Some("true")
}

/// `SculkShriekerBlockEntity` runtime state: the vibration system's data and
/// `warningLevel`.
#[derive(Clone, Debug, Default)]
pub struct Shrieker {
    pub vibration: VibrationData,
    pub warning_level: i32,
}

impl Shrieker {
    /// `SculkShriekerBlockEntity.loadAdditional`.
    pub fn from_nbt(tag: &Compound) -> Self {
        Self {
            vibration: tag
                .get_compound("listener")
                .map(VibrationData::from_nbt)
                .unwrap_or_default(),
            warning_level: match tag.get("warning_level") {
                Some(Tag::Int(i)) => *i,
                _ => 0,
            },
        }
    }
}

/// `SculkShriekerBlockEntity.VibrationUser`.
#[derive(Clone, Copy, Debug)]
pub struct ShriekerUser {
    pub pos: BlockPos,
}

impl User for ShriekerUser {
    fn listener_radius(&self) -> i32 {
        LISTENER_RADIUS
    }

    fn position_source(&self) -> PositionSource {
        PositionSource::Block(self.pos)
    }

    /// `getListenableEvents` = `GameEventTags.SHRIEKER_CAN_LISTEN`.
    fn listenable_events(&self) -> &'static str {
        "minecraft:shrieker_can_listen"
    }

    /// `canReceiveVibration`: not shrieking, and the source is a
    /// player — see [`ShriekerUser::can_receive_vibration_from`].
    fn can_receive_vibration(&self, world: &World, _pos: BlockPos, _event: GameEvent, _ctx: &GameEventCtx) -> bool {
        !shrieking(world.block_state(self.pos))
    }

    /// The `tryGetPlayer(context.sourceEntity())` half of `canReceiveVibration`
    /// . The port's player test is the direct source only (a
    /// projectile whose owner is a player does not qualify — documented).
    fn can_receive_vibration_from(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        ctx: &GameEventCtx,
        source: Option<SourceFlags>,
    ) -> bool {
        self.can_receive_vibration(world, pos, event, ctx) && source.is_some_and(|s| s.player)
    }

    /// `onReceiveVibration` → `tryShriek(level, player)`.
    fn on_receive_vibration<A: LevelAccess>(
        &self,
        access: &mut A,
        _pos: BlockPos,
        _event: GameEvent,
        source_entity: Option<i32>,
        _projectile_owner: Option<i32>,
        _receiving_distance: f32,
    ) {
        try_shriek(access, self.pos, source_entity);
    }

    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        true
    }
}

/// `SculkShriekerBlockEntity.tryShriek`: a player source only
/// (`if (player != null)`), reset the BE warning level, then
/// shriek — unless `canRespond` is on and the shared warn ladder refuses
/// (`!canRespond(level) || this.tryToWarn(level, player)`).
pub fn try_shriek<A: LevelAccess>(access: &mut A, pos: BlockPos, player: Option<i32>) {
    let Some(player) = player else {
        return;
    };
    let state = access.get_block(pos);
    if shrieking(state) {
        return;
    }
    if let Some(s) = access.world_mut().sculk_shrieker_mut(pos) {
        s.warning_level = 0;
    }
    if !can_respond(
        can_summon(state),
        access.difficulty(),
        access.gamerule_int("spawn_wardens") != 0,
    ) || try_to_warn(access, pos, player)
    {
        shriek(access, pos, state, Some(player));
    }
}

/// `tryToWarn` — `WardenSpawnTracker.tryWarn` on the host
/// ([`crate::access::LevelAccess::warden_try_warn`]); the new shared level
/// becomes the BE's `warningLevel`.
fn try_to_warn<A: LevelAccess>(access: &mut A, pos: BlockPos, player: i32) -> bool {
    let Some(level) = access.warden_try_warn(pos, player) else {
        return false;
    };
    if let Some(s) = access.world_mut().sculk_shrieker_mut(pos) {
        s.warning_level = level;
    }
    true
}

/// `SculkShriekerBlockEntity.canRespond`.
pub fn can_respond(can_summon: bool, difficulty: &str, spawn_wardens: bool) -> bool {
    can_summon && difficulty != "peaceful" && spawn_wardens
}

/// The block state's `CAN_SUMMON` (`SculkShriekerBlock`).
fn can_summon(state: BlockState) -> bool {
    state.property("can_summon") == Some("true")
}

/// One queued `SculkShriekerBlockEntity.tryRespond` — the
/// response body runs on the host (the `SpawnUtil.trySpawnMob` warden
/// attempt, the reply sound and `Warden.applyDarknessAround` need its entity
/// and player stores).
#[derive(Clone, Copy, Debug)]
pub struct ShriekerResponse {
    /// `getBlockPos()`.
    pub pos: BlockPos,
    /// `canRespond`'s `CAN_SUMMON` read — the BE's block state at
    /// queue time (the removed state on the `preRemoveSideEffects` path).
    pub can_summon: bool,
    /// The BE's `warningLevel`.
    pub warning_level: i32,
}

/// Queue the response (the `beacons_removed` convention —
/// [`World::take_shrieker_responses`]).
fn queue_response(world: &mut World, pos: BlockPos, state: BlockState) {
    let warning_level = world
        .sculk_shriekers
        .iter()
        .find(|(p, _)| *p == pos)
        .map(|(_, s)| s.warning_level)
        .unwrap_or(0);
    world.shrieker_responses.push(ShriekerResponse {
        pos,
        can_summon: can_summon(state),
        warning_level,
    });
}

/// `BlockEntity.preRemoveSideEffects` (`SculkShriekerBlockEntity`,
/// dispatched from `LevelChunk.setBlockState`, `LevelChunk`): a
/// shrieker removed while SHRIEKING answers immediately ("the shrieker
/// spawns a warden … immediately if the sculk shrieker is destroyed").
pub fn pre_remove_side_effects(world: &mut World, pos: BlockPos, state: BlockState) {
    if !shrieking(state) {
        return;
    }
    queue_response(world, pos, state);
}

/// `SculkShriekerBlockEntity.shriek`.
fn shriek<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState, source: Option<i32>) {
    let _ = access.set_block(pos, crate::blocks::set(state, "shrieking", "true"), flags::UPDATE_CLIENTS);
    if let Some(block) = Block::from_name(SHRIEKER) {
        access.schedule_block_tick(pos, block, SHRIEKING_TICKS, 0);
    }
    access.broadcast_level_event_at(SHRIEK_LEVEL_EVENT, pos, 0);
    access.game_event_at(GameEvent::SHRIEK, pos, GameEventCtx::of_source(source));
}

/// `SculkShriekerBlock.tick` (`SculkShriekerBlock`): clear
/// SHRIEKING (flag 3) and run `tryRespond` — the response body queues for
/// the host ([`ShriekerResponse`]).
pub fn scheduled_tick<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState) {
    if shrieking(state) {
        let _ = access.set_block(pos, crate::blocks::set(state, "shrieking", "false"), flags::UPDATE_CLIENTS);
        queue_response(access.world_mut(), pos, state);
    }
}

fn listener_for(pos: BlockPos) -> Listener {
    Listener {
        source: PositionSource::Block(pos),
        radius: LISTENER_RADIUS,
        delivery: DeliveryMode::Unspecified,
        target: ListenerTarget::Vibration { pos },
        handle: handle_listener,
    }
}

/// `VibrationSystem.Listener.handleGameEvent` for a shrieker.
fn handle_listener(
    world: &mut World,
    listener: &Listener,
    event: GameEvent,
    ctx: &GameEventCtx,
    source_pos: Vec3,
    source: Option<SourceFlags>,
    game_time: i64,
    _back_signals: &crate::game_event::BackSignals,
) -> bool {
    let ListenerTarget::Vibration { pos } = listener.target else {
        return false;
    };
    let Some(idx) = world.sculk_shriekers.iter().position(|(p, _)| *p == pos) else {
        return false;
    };
    let mut data = std::mem::take(&mut world.sculk_shriekers[idx].1.vibration);
    let accepted = vibration::handle_game_event(
        world,
        &mut data,
        &ShriekerUser { pos },
        event,
        ctx,
        source,
        source_pos,
        game_time,
    );
    if let Some(entry) = world.sculk_shriekers.get_mut(idx) {
        entry.1.vibration = data;
    }
    accepted
}

/// `Level.tickBlockEntities` for the shriekers — `VibrationSystem.Ticker.tick`
/// per ticking BE (`SculkShriekerBlock.getTicker`, of the block).
pub fn tick_shriekers<A: LevelAccess>(access: &mut A) {
    let mut i = 0;
    loop {
        let pos = match access.world().sculk_shriekers.get(i) {
            Some((p, s)) => {
                if s.vibration.is_idle() {
                    i += 1;
                    continue;
                }
                *p
            }
            None => break,
        };
        if !access.world().should_tick_block_entity_at(pos) {
            i += 1;
            continue;
        }
        let mut data = std::mem::take(&mut access.world_mut().sculk_shriekers[i].1.vibration);
        vibration::tick(access, &mut data, &ShriekerUser { pos });
        if let Some(entry) = access.world_mut().sculk_shriekers.get_mut(i) {
            entry.1.vibration = data;
        }
        i += 1;
    }
}

impl World {
    /// `World.sculk_shriekers` lookup.
    pub fn sculk_shrieker_mut(&mut self, pos: BlockPos) -> Option<&mut Shrieker> {
        self.sculk_shriekers.iter_mut().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// Drain the queued `tryRespond` runs ([`queue_response`], the
    /// `beacons_removed` convention).
    pub fn take_shrieker_responses(&mut self) -> Vec<ShriekerResponse> {
        std::mem::take(&mut self.shrieker_responses)
    }

    /// `SculkShriekerBlock.newBlockEntity` + `LevelChunk.addGameEventListener`.
    pub fn ensure_sculk_shrieker(&mut self, pos: BlockPos) {
        if self.sculk_shriekers.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let s = self.block_entity(pos).map(Shrieker::from_nbt).unwrap_or_default();
        self.sculk_shriekers.push((pos, s));
        self.register_game_event_listener(listener_for(pos));
    }

    /// `LevelChunk`:
    /// discard the BE and unregister its listener.
    pub fn remove_sculk_shrieker(&mut self, pos: BlockPos) {
        if let Some(idx) = self.sculk_shriekers.iter().position(|(p, _)| *p == pos) {
            self.sculk_shriekers.remove(idx);
            self.unregister_game_event_listener(&listener_for(pos));
        }
    }

    /// Register the listeners of the shriekers in a freshly loaded chunk.
    pub fn register_sculk_shriekers_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let found: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| matches!(id, SHRIEKER | "sculk_shrieker"))
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if found.is_empty() {
            return;
        }
        let existing: rustc_hash::FxHashSet<BlockPos> =
            self.sculk_shriekers.iter().map(|(q, _)| *q).collect();
        for (p, tag) in found {
            if existing.contains(&p) {
                continue;
            }
            self.sculk_shriekers.push((p, Shrieker::from_nbt(&tag)));
            self.register_game_event_listener(listener_for(p));
        }
    }

    /// Persist + drop the shriekers of a chunk that is about to unload.
    pub fn unload_sculk_shriekers_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<BlockPos> = self
            .sculk_shriekers
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, _)| *p)
            .collect();
        for p in going {
            persist_shrieker(self, p);
            self.remove_sculk_shrieker(p);
        }
    }
}

/// `SculkShriekerBlockEntity.saveAdditional`: `warning_level` +
/// `listener` into the chunk's stored BE compound.
pub fn persist_shrieker(world: &mut World, pos: BlockPos) {
    let Some(s) = world.sculk_shriekers.iter().find(|(p, _)| *p == pos).map(|(_, s)| s.clone()) else {
        return;
    };
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(SHRIEKER.to_string()));
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
    }
    tag.insert("warning_level", Tag::Int(s.warning_level));
    tag.insert("listener", Tag::Compound(s.vibration.to_nbt()));
    world.set_block_entity(pos, tag);
}
