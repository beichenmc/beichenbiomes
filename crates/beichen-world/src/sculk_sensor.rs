//! Sculk sensor — port of `SculkSensorBlock`,
//! `block/entity/SculkSensorBlockEntity` and the calibrated pair
//! `CalibratedSculkSensorBlock` / `CalibratedSculkSensorBlockEntity`
//! (26.2).
//!
//! Runtime state lives in [`World::sculk_sensors`] (the beehive convention,
//! `beehive.rs`) and persists through the chunk's stored BE compound
//! (`listener` + `last_vibration_frequency`,
//! `SculkSensorBlockEntity`). Each sensor registers a
//! [`Listener`] in its chunk section's registry (`LevelChunk.addGameEventListener`,
//! `LevelChunk`); a posted game event schedules a candidate
//! vibration through [`crate::vibration::handle_game_event`], and the
//! per-tick [`tick_sensors`] delivers it (`VibrationSystem.Ticker.tick`).
//!
//! Omitted (documented): the redstone output (`ownSignal`/`getDirectSignal`
//! and `updateNeighbours`' `updateNeighborsAt` pulses — the port has no
//! weak-power system), the `stepOn` forced STEP shortcut
//! (`SculkSensorBlock` — the normal STEP emission reaches the
//! sensor through the listener registry instead), the vibration particle and
//! the `AVOID_VIBRATION` advancement.

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use crate::game_event::{
    DeliveryMode, GameEvent, GameEventCtx, Listener, ListenerTarget, PositionSource,
    SourceFlags,
};
use crate::state::World;
use crate::update::flags;
use crate::vibration::{self, User, VibrationData};

/// `SculkSensorBlock.ACTIVE_TICKS` (`SculkSensorBlock`), the
/// `getActiveTicks()` default.
pub const ACTIVE_TICKS: i32 = 30;
/// `CalibratedSculkSensorBlock.getActiveTicks` (`CalibratedSculkSensorBlock`).
pub const CALIBRATED_ACTIVE_TICKS: i32 = 10;
/// `SculkSensorBlock.COOLDOWN_TICKS` (`SculkSensorBlock`).
pub const COOLDOWN_TICKS: i32 = 10;
/// `VibrationUser.LISTENER_RANGE` (`SculkSensorBlockEntity`).
pub const LISTENER_RANGE: i32 = 8;
/// `CalibratedSculkSensorBlockEntity.VibrationUser.getListenerRadius`.
pub const CALIBRATED_LISTENER_RANGE: i32 = 16;

pub const SENSOR: &str = "minecraft:sculk_sensor";
pub const CALIBRATED_SENSOR: &str = "minecraft:calibrated_sculk_sensor";

/// Whether `name` is a sculk sensor block (`SculkSensorBlock` or its
/// calibrated subclass).
pub fn is_sculk_sensor(name: &str) -> bool {
    name == SENSOR || name == CALIBRATED_SENSOR
}

/// `SculkSensorBlock.getPhase` (`SculkSensorBlock`) by the
/// `sculk_sensor_phase` property.
fn phase(state: BlockState) -> &'static str {
    crate::blocks::prop(state, "sculk_sensor_phase").unwrap_or("inactive")
}

/// `SculkSensorBlock.canActivate` (`SculkSensorBlock`).
pub fn can_activate(state: BlockState) -> bool {
    phase(state) == "inactive"
}

/// `SculkSensorBlockEntity` runtime state: the vibration system's data
/// (`vibrationData`) and `lastVibrationFrequency`.
#[derive(Clone, Debug, Default)]
pub struct SculkSensor {
    pub vibration: VibrationData,
    pub last_vibration_frequency: u8,
}

impl SculkSensor {
    /// `SculkSensorBlockEntity.loadAdditional`.
    pub fn from_nbt(tag: &Compound) -> Self {
        Self {
            vibration: tag
                .get_compound("listener")
                .map(VibrationData::from_nbt)
                .unwrap_or_default(),
            last_vibration_frequency: match tag.get("last_vibration_frequency") {
                Some(Tag::Int(i)) => (*i).clamp(0, 255) as u8,
                _ => 0,
            },
        }
    }
}

/// `SculkSensorBlockEntity.VibrationUser` (`SculkSensorBlockEntity`)
/// and its calibrated override (`CalibratedSculkSensorBlockEntity`).
#[derive(Clone, Copy, Debug)]
pub struct SensorUser {
    pub pos: BlockPos,
    pub calibrated: bool,
    /// `getBackSignal` sampled at post time for a calibrated sensor.
    pub back_signal: i32,
}

/// Read-only/write-through projection of a [`LevelAccess`] as the
/// [`ShapeContext`](crate::access::ShapeContext) the redstone getters take.
/// Every method delegates, so host-only reads such as
/// `chest_open_count` (an open trapped chest) are exact.
struct SignalAccess<'a, A: LevelAccess + ?Sized> {
    access: &'a mut A,
}

impl<A: LevelAccess + ?Sized> crate::access::ShapeContext for SignalAccess<'_, A> {
    fn behaviors(&self) -> &crate::blocks::BlockBehaviors {
        self.access.behaviors()
    }
    fn get_block(&self, pos: BlockPos) -> BlockState {
        <A as crate::access::ShapeContext>::get_block(self.access, pos)
    }
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        <A as crate::access::ShapeContext>::set_block(self.access, pos, state, flags)
    }
    fn destroy_block(
        &mut self,
        pos: BlockPos,
        drop: bool,
        breaker: Option<crate::update::EntityId>,
    ) -> bool {
        <A as crate::access::ShapeContext>::destroy_block(self.access, pos, drop, breaker)
    }
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32) {
        <A as crate::access::ShapeContext>::schedule_block_tick(
            self.access, pos, block, delay, priority,
        );
    }
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: crate::fluid::FluidKind, delay: i32) {
        <A as crate::access::ShapeContext>::schedule_fluid_tick(self.access, pos, fluid, delay);
    }
    fn min_y(&self) -> i32 {
        self.access.min_y()
    }
    fn max_y(&self) -> i32 {
        self.access.max_y()
    }
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec {
        self.access.dimension_spec()
    }
    fn game_rng(&mut self) -> mc_random::GameRng {
        <A as crate::access::ShapeContext>::game_rng(self.access)
    }
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> {
        <A as crate::access::ShapeContext>::level_random(self.access)
    }
    fn gamerule_int(&self, rule: &str) -> i64 {
        self.access.gamerule_int(rule)
    }
    fn block_light_at(&self, pos: BlockPos) -> i32 {
        <A as crate::access::ShapeContext>::block_light_at(self.access, pos)
    }
    fn sky_light_at(&self, pos: BlockPos) -> i32 {
        <A as crate::access::ShapeContext>::sky_light_at(self.access, pos)
    }
    fn sky_darken(&self) -> i32 {
        <A as crate::access::ShapeContext>::sky_darken(self.access)
    }
    fn day_time(&self) -> i64 {
        <A as crate::access::ShapeContext>::day_time(self.access)
    }
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool {
        <A as crate::access::ShapeContext>::has_scheduled_block_tick(self.access, pos, block)
    }
    fn potent_sulfur_reset_countdown(&mut self, pos: BlockPos) {
        <A as crate::access::ShapeContext>::potent_sulfur_reset_countdown(self.access, pos);
    }
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 {
        <A as crate::access::ShapeContext>::comparator_output_signal(self.access, pos)
    }
    fn has_analog_output(&self, state: BlockState) -> bool {
        <A as crate::access::ShapeContext>::has_analog_output(self.access, state)
    }
    fn analog_output_at(&self, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
        <A as crate::access::ShapeContext>::analog_output_at(self.access, pos, state, direction)
    }
    fn frame_analog_in_cell(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        <A as crate::access::ShapeContext>::frame_analog_in_cell(self.access, cell, facing)
    }
    fn chest_open_count(&self, pos: BlockPos) -> i32 {
        <A as crate::access::ShapeContext>::chest_open_count(self.access, pos)
    }
    fn jukebox_playing(&self, pos: BlockPos) -> bool {
        <A as crate::access::ShapeContext>::jukebox_playing(self.access, pos)
    }
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool {
        <A as crate::access::ShapeContext>::cat_sitting_on_chest(self.access, pos)
    }
    fn moving_piston_at(&self, pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        <A as crate::access::ShapeContext>::moving_piston_at(self.access, pos)
    }
}

fn calibrated_back_direction(state: BlockState) -> u8 {
    let facing = crate::blocks::prop(state, "facing")
        .and_then(crate::blocks::dir::from_name)
        .unwrap_or(crate::blocks::dir::NORTH);
    crate::blocks::dir::opposite(facing)
}

pub fn calibrated_back_signal<A: LevelAccess + ?Sized>(
    access: &mut A,
    pos: BlockPos,
    state: BlockState,
) -> i32 {
    let back = calibrated_back_direction(state);
    let view = SignalAccess { access };
    crate::blocks::redstone::signal(&view, crate::neighbor::relative(pos, back), back)
}

/// `CalibratedSculkSensorBlockEntity.VibrationUser.getBackSignal`, sampled
/// after the host resolves the source and before the world is borrowed
/// mutably for the post: the signal on the face opposite FACING of every
/// calibrated sensor in the delivery snapshot. Vanilla makes this decision
/// once in `canReceiveVibration`; the stored value is what the listener reads.
pub fn calibrated_back_signals<A: LevelAccess + ?Sized>(
    access: &mut A,
    event: GameEvent,
    listeners: &[(Listener, Vec3)],
) -> crate::game_event::BackSignals {
    let mut out = crate::game_event::BackSignals::default();
    // `VibrationSystem.Listener.handleGameEvent` returns from
    // `isValidVibration` (the `#minecraft:vibrations` tag) before
    // `canReceiveVibration` (`VibrationSystem`): SHRIEK and
    // every other non-vibration event must not read back inputs or allocate.
    if !event.is("minecraft:vibrations") {
        return out;
    }
    for (listener, _) in listeners {
        let ListenerTarget::Vibration { pos } = listener.target else {
            continue;
        };
        let state = access.get_block(pos);
        if state.block().name() != CALIBRATED_SENSOR {
            continue;
        }
        let signal = calibrated_back_signal(access, pos, state);
        out.insert(pos, signal);
    }
    out
}

impl User for SensorUser {
    fn listener_radius(&self) -> i32 {
        if self.calibrated {
            CALIBRATED_LISTENER_RANGE
        } else {
            LISTENER_RANGE
        }
    }

    fn position_source(&self) -> PositionSource {
        PositionSource::Block(self.pos)
    }

    /// `VibrationUser.canReceiveVibration` (`SculkSensorBlockEntity:
    /// 102-111`): never its own place/destroy, otherwise any event with a
    /// vibration frequency while the sensor is inactive. The calibrated
    /// subclass first compares the event frequency with the redstone strength
    /// on its back face (`CalibratedSculkSensorBlockEntity`): a
    /// non-zero back signal admits only the matching frequency.
    fn can_receive_vibration(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        _ctx: &GameEventCtx,
    ) -> bool {
        if pos == self.pos && (event == GameEvent::BLOCK_DESTROY || event == GameEvent::BLOCK_PLACE) {
            return false;
        }
        let frequency = vibration::get_game_event_frequency(event);
        if frequency == 0 {
            return false;
        }
        if self.calibrated {
            let comparison = self.back_signal;
            if comparison != 0 && i32::from(frequency) != comparison {
                return false;
            }
        }
        can_activate(world.block_state(self.pos))
    }

    /// `VibrationUser.canTriggerAvoidVibration`
    /// (`SculkSensorBlockEntity`).
    fn can_trigger_avoid_vibration(&self) -> bool {
        true
    }

    /// `VibrationUser.onReceiveVibration` (`SculkSensorBlockEntity:
    /// 113-134`): record the frequency, compute the redstone strength for the
    /// receiving distance and activate.
    fn on_receive_vibration<A: LevelAccess>(
        &self,
        access: &mut A,
        _pos: BlockPos,
        event: GameEvent,
        source_entity: Option<i32>,
        _projectile_owner: Option<i32>,
        receiving_distance: f32,
    ) {
        let state = access.get_block(self.pos);
        if !can_activate(state) {
            return;
        }
        let freq = vibration::get_game_event_frequency(event);
        if let Some(s) = access.world_mut().sculk_sensor_mut(self.pos) {
            s.last_vibration_frequency = freq;
        }
        let power = vibration::get_redstone_strength_for_distance(receiving_distance, self.listener_radius());
        activate(access, source_entity, self.pos, state, power, freq, self.calibrated);
    }

    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        true
    }
}

/// `SculkSensorBlock.activate` (`SculkSensorBlock`): the ACTIVE
/// phase + power write (flag 3), the active-ticks schedule, the resonance
/// cascade, `gameEvent(SCULK_SENSOR_TENDRILS_CLICKING)` and the clicking
/// sound unless waterlogged. The `updateNeighbours` redstone pulse is
/// omitted (see the module doc).
fn activate<A: LevelAccess>(
    access: &mut A,
    source_entity: Option<i32>,
    pos: BlockPos,
    state: BlockState,
    power: i32,
    vibration_frequency: u8,
    calibrated: bool,
) {
    let next = crate::blocks::set(
        crate::blocks::set(state, "sculk_sensor_phase", "active"),
        "power",
        &power.to_string(),
    );
    // `level.setBlockAndUpdate(pos, …)` (`SculkSensorBlock`): flags 3, so the neighbours hear it.
    let _ = access.set_block(pos, next, flags::UPDATE_ALL);
    let active_ticks = if calibrated { CALIBRATED_ACTIVE_TICKS } else { ACTIVE_TICKS };
    if let Some(block) = Block::from_name(state.block().name()) {
        access.schedule_block_tick(pos, block, active_ticks, 0);
        // `updateNeighbours` (`SculkSensorBlock`): the cell and the one below.
        crate::behavior::update_neighbors_at(access, pos, block);
        crate::behavior::update_neighbors_at(access, crate::blocks::connect::offset(pos, crate::blocks::dir::DOWN), block);
    }
    try_resonate_vibration(access, source_entity, pos, vibration_frequency);
    access.game_event_at(
        GameEvent::SCULK_SENSOR_TENDRILS_CLICKING,
        pos,
        GameEventCtx::of_source(source_entity),
    );
    if state.property("waterlogged") != Some("true") {
        let pitch = crate::blocks::misc::level_next_f32(access) * 0.2 + 0.8;
        access.broadcast_sound_at(pos, "minecraft:block.sculk_sensor.clicking", 1.0, pitch);
    }
}

/// `SculkSensorBlock.RESONANCE_PITCH_BEND` (`SculkSensorBlock`):
/// `NoteBlock.getPitchFromNote` over the 16-entry tone map.
fn resonance_pitch(vibration_frequency: u8) -> f32 {
    const TONE_MAP: [i32; 16] = [0, 0, 2, 4, 6, 7, 9, 10, 12, 14, 15, 18, 19, 21, 22, 24];
    let note = TONE_MAP[vibration_frequency as usize & 15];
    (2.0f64).powf((note as f64 - 12.0) / 12.0) as f32
}

/// `SculkSensorBlock.tryResonateVibration` (`SculkSensorBlock`):
/// each adjacent `#minecraft:vibration_resonators` block posts the
/// `RESONATE_<freq>` game event at its own cell (`Context.of(source, state)`)
/// and plays the amethyst resonate sound.
fn try_resonate_vibration<A: LevelAccess>(
    access: &mut A,
    source_entity: Option<i32>,
    pos: BlockPos,
    vibration_frequency: u8,
) {
    for (dx, dy, dz) in [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ] {
        let rel = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let state = access.get_block(rel);
        if state.is_in_tag("minecraft:vibration_resonators") {
            access.game_event_at(
                crate::vibration::get_resonance_event_by_frequency(vibration_frequency),
                rel,
                GameEventCtx::of(source_entity, Some(state)),
            );
            access.broadcast_sound_at(
                rel,
                "minecraft:block.amethyst_block.resonate",
                1.0,
                resonance_pitch(vibration_frequency),
            );
        }
    }
}

/// `SculkSensorBlock.deactivate` (`SculkSensorBlock`): the
/// COOLDOWN phase with power 0 (flag 3) and the cooldown schedule.
fn deactivate<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState) {
    let next = crate::blocks::set(
        crate::blocks::set(state, "sculk_sensor_phase", "cooldown"),
        "power",
        "0",
    );
    // `level.setBlockAndUpdate(pos, …)` (`SculkSensorBlock`) then `updateNeighbours`.
    let _ = access.set_block(pos, next, flags::UPDATE_ALL);
    if let Some(block) = Block::from_name(state.block().name()) {
        access.schedule_block_tick(pos, block, COOLDOWN_TICKS, 0);
        crate::behavior::update_neighbors_at(access, pos, block);
        crate::behavior::update_neighbors_at(access, crate::blocks::connect::offset(pos, crate::blocks::dir::DOWN), block);
    }
}

/// `SculkSensorBlock.tick` (`SculkSensorBlock`): ACTIVE →
/// deactivate; COOLDOWN → INACTIVE (flag 3) plus the clicking-stop sound
/// unless waterlogged.
pub fn scheduled_tick<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState) {
    match phase(state) {
        "active" => deactivate(access, pos, state),
        "cooldown" => {
            let next = crate::blocks::set(state, "sculk_sensor_phase", "inactive");
            let _ = access.set_block(pos, next, flags::UPDATE_CLIENTS);
            if state.property("waterlogged") != Some("true") {
                let pitch = crate::blocks::misc::level_next_f32(access) * 0.2 + 0.8;
                access.broadcast_sound_at(pos, "minecraft:block.sculk_sensor.clicking_stop", 1.0, pitch);
            }
        }
        _ => {}
    }
}

/// `SculkSensorBlockEntity.VibrationUser` at `pos` as a [`Listener`]
/// (`VibrationSystem.Listener` over `getListenerSource`/`getListenerRadius`,
/// `VibrationSystem`); delivery is `UNSPECIFIED` (inline).
fn listener_for(pos: BlockPos, calibrated: bool) -> Listener {
    Listener {
        source: PositionSource::Block(pos),
        radius: SensorUser { pos, calibrated, back_signal: 0 }.listener_radius(),
        delivery: DeliveryMode::Unspecified,
        target: ListenerTarget::Vibration { pos },
        handle: handle_listener,
    }
}

/// `VibrationSystem.Listener.handleGameEvent` (`VibrationSystem`)
/// as the registry's delivery fn: the sensor at the listener's position
/// schedules a candidate (validity, can-receive and occlusion are checked in
/// [`vibration::handle_game_event`]).
fn handle_listener(
    world: &mut World,
    listener: &Listener,
    event: GameEvent,
    ctx: &GameEventCtx,
    source_pos: Vec3,
    source: Option<SourceFlags>,
    game_time: i64,
    back_signals: &crate::game_event::BackSignals,
) -> bool {
    let ListenerTarget::Vibration { pos } = listener.target else {
        return false;
    };
    let Some(idx) = world.sculk_sensors.iter().position(|(p, _)| *p == pos) else {
        return false;
    };
    let calibrated = world.sculk_sensors[idx].0 == pos
        && world.block_state(pos).block().name() == CALIBRATED_SENSOR;
    let mut data = std::mem::take(&mut world.sculk_sensors[idx].1.vibration);
    let user = SensorUser {
        pos,
        calibrated,
        back_signal: back_signals.get(&pos).copied().unwrap_or(0),
    };
    let accepted = vibration::handle_game_event(
        world, &mut data, &user, event, ctx, source, source_pos, game_time,
    );
    if let Some(entry) = world.sculk_sensors.get_mut(idx) {
        entry.1.vibration = data;
    }
    accepted
}

/// `Level.tickBlockEntities` for the sensors — the `BLOCK_ENTITIES` phase
/// (`SculkSensorBlock.getTicker`, `SculkSensorBlock`:
/// `VibrationSystem.Ticker.tick` per ticking BE). Insertion order matches
/// vanilla's ticking-BE iteration (`World::sculk_sensors`).
pub fn tick_sensors<A: LevelAccess>(access: &mut A) {
    let mut i = 0;
    loop {
        let pos = match access.world().sculk_sensors.get(i) {
            Some((pos, s)) => {
                if s.vibration.is_idle() {
                    i += 1;
                    continue;
                }
                *pos
            }
            None => break,
        };
        if !access.world().should_tick_block_entity_at(pos) {
            i += 1;
            continue;
        }
        let calibrated = access.world().block_state(pos).block().name() == CALIBRATED_SENSOR;
        let mut data = std::mem::take(&mut access.world_mut().sculk_sensors[i].1.vibration);
        let user = SensorUser { pos, calibrated, back_signal: 0 };
        vibration::tick(access, &mut data, &user);
        if let Some(entry) = access.world_mut().sculk_sensors.get_mut(i) {
            entry.1.vibration = data;
        }
        i += 1;
    }
}

impl World {
    /// `SculkSensorBlockEntity` read: the sensor at `pos`, if any.
    pub fn sculk_sensor(&self, pos: BlockPos) -> Option<&SculkSensor> {
        self.sculk_sensors.iter().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// `World.sculk_sensors` lookup (`Level.getBlockEntity` for the ticking copy).
    pub fn sculk_sensor_mut(&mut self, pos: BlockPos) -> Option<&mut SculkSensor> {
        self.sculk_sensors.iter_mut().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// `SculkSensorBlock.newBlockEntity` + `LevelChunk.addGameEventListener`
    /// (`LevelChunk`): create the sensor state (from the stored
    /// BE compound when present) and register its listener.
    pub fn ensure_sculk_sensor(&mut self, pos: BlockPos, calibrated: bool) {
        if self.sculk_sensors.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let s = self.block_entity(pos).map(SculkSensor::from_nbt).unwrap_or_default();
        self.sculk_sensors.push((pos, s));
        self.register_game_event_listener(listener_for(pos, calibrated));
    }

    /// `LevelChunk`:
    /// discard the BE and unregister its listener.
    pub fn remove_sculk_sensor(&mut self, pos: BlockPos, calibrated: bool) {
        if let Some(idx) = self.sculk_sensors.iter().position(|(p, _)| *p == pos) {
            self.sculk_sensors.remove(idx);
            self.unregister_game_event_listener(&listener_for(pos, calibrated));
        }
    }

    /// Register the listeners of every sensor in a freshly loaded chunk
    /// (`LevelChunk.postProcessGameEvents`-equivalent, `LevelChunk:
    /// 703-710` over the loaded BEs).
    pub fn register_sculk_sensors_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let found: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(id, SENSOR | CALIBRATED_SENSOR | "sculk_sensor" | "calibrated_sculk_sensor")
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if found.is_empty() {
            return;
        }
        let existing: rustc_hash::FxHashSet<BlockPos> =
            self.sculk_sensors.iter().map(|(q, _)| *q).collect();
        for (p, tag) in found {
            if existing.contains(&p) {
                continue;
            }
            let calibrated = tag.get_str("id").is_some_and(|id| id.ends_with("calibrated_sculk_sensor"));
            self.sculk_sensors.push((p, SculkSensor::from_nbt(&tag)));
            self.register_game_event_listener(listener_for(p, calibrated));
        }
    }

    /// Persist + drop the sensors of a chunk that is about to unload.
    pub fn unload_sculk_sensors_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, bool)> = self
            .sculk_sensors
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, _)| (*p, self.block_state(*p).block().name() == CALIBRATED_SENSOR))
            .collect();
        for (p, calibrated) in going {
            persist_sensor(self, p, calibrated);
            self.remove_sculk_sensor(p, calibrated);
        }
    }
}

/// `SculkSensorBlockEntity.saveAdditional`: `listener` +
/// `last_vibration_frequency` into the chunk's stored BE compound.
pub fn persist_sensor(world: &mut World, pos: BlockPos, calibrated: bool) {
    let Some(s) = world.sculk_sensors.iter().find(|(p, _)| *p == pos).map(|(_, s)| s.clone()) else {
        return;
    };
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        let id = if calibrated { CALIBRATED_SENSOR } else { SENSOR };
        tag.insert("id", Tag::String(id.to_string()));
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
    }
    tag.insert("listener", Tag::Compound(s.vibration.to_nbt()));
    tag.insert("last_vibration_frequency", Tag::Int(s.last_vibration_frequency as i32));
    world.set_block_entity(pos, tag);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SculkSensorBlock.RESONANCE_PITCH_BEND` ends at the top tone map entry.
    #[test]
    fn resonance_pitch_table() {
        assert!((resonance_pitch(2) - 2f32.powf((2.0 - 12.0) / 12.0)).abs() < 1e-6);
        assert!((resonance_pitch(15) - 2f32.powf((24.0 - 12.0) / 12.0)).abs() < 1e-6);
    }

    #[test]
    fn sensor_names() {
        assert!(is_sculk_sensor(SENSOR));
        assert!(is_sculk_sensor(CALIBRATED_SENSOR));
        assert!(!is_sculk_sensor("minecraft:sculk_shrieker"));
    }

    /// Vanilla checks `VibrationSystem.User.isValidVibration` before
    /// `canReceiveVibration` (`VibrationSystem`), so a SHRIEK
    /// never reads calibrated back inputs. The map must remain allocation-free
    /// for that case.
    #[test]
    fn non_vibration_event_does_not_sample_calibrated_back_inputs() {
        use crate::offline::OfflineLevel;
        use mc_data::math::ChunkPos;
        use mc_world::Chunk;
        use mc_world::chunk::HeightRange;

        let pos = BlockPos::new(0, 201, 0);
        let cp = ChunkPos::new(0, 0);
        let sensor = Block::from_name(CALIBRATED_SENSOR).expect("calibrated sensor");
        let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
        chunk.set_block(pos, sensor.default_state());
        let mut level = OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").expect("offline level");
        level.world.insert_offline_chunk(chunk);
        let listeners = [(listener_for(pos, true), Vec3::new(0.5, 201.5, 0.5))];

        let ignored = calibrated_back_signals(&mut level, GameEvent::SHRIEK, &listeners);
        assert_eq!(ignored.capacity(), 0, "SHRIEK must not allocate back-signal samples");

        let sampled = calibrated_back_signals(&mut level, GameEvent::STEP, &listeners);
        assert_eq!(sampled.get(&pos), Some(&0), "a vibration event samples the calibrated listener");
    }
}
