//! VibrationSystem — port of
//! `VibrationSystem`,
//! `VibrationInfo` and `VibrationSelector` (26.2).
//!
//! The vibration stream a `GameEventListener` backed by a `VibrationSystem`
//! (the sculk sensor family) consumes: a posted game event becomes a
//! *candidate* (`VibrationSystem.Listener.handleGameEvent`,
//! `VibrationSystem`), one candidate per game tick wins the
//! [`VibrationSelector`], travels `calculateTravelTimeInTicks`
//! ticks (floor of the distance) and is then delivered to
//! `User::on_receive_vibration` (`receiveVibration`).
//!
//! The vibration particle (`VibrationParticleOption`) is client-only and
//! unmodelled (the beehive convention), as are the
//! `CriteriaTriggers.AVOID_VIBRATION` advancement and
//! `User::on_data_changed`'s `setChanged` (the BE lists persist at chunk
//! unload — `beehive.rs`).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use uuid::Uuid;

use crate::game_event::{GameEvent, GameEventCtx, SourceFlags};
use crate::state::World;
use crate::update::EntityId;

/// `VibrationSystem.NO_VIBRATION_FREQUENCY` (`VibrationSystem`).
pub const NO_VIBRATION_FREQUENCY: u8 = 0;

/// `VibrationSystem.VIBRATION_FREQUENCY_FOR_EVENT`
/// (`VibrationSystem`) — the per-event vibration frequency
/// (sculk-sensor `last_vibration_frequency` / calibrated-filter values).
/// Unlisted events read `NO_VIBRATION_FREQUENCY`.
pub fn get_game_event_frequency(event: GameEvent) -> u8 {
    use GameEvent as E;
    match event {
        E::STEP | E::SWIM | E::FLAP => 1,
        E::PROJECTILE_LAND | E::HIT_GROUND | E::SPLASH | E::BOUNCE => 2,
        E::ITEM_INTERACT_FINISH | E::PROJECTILE_SHOOT | E::INSTRUMENT_PLAY => 3,
        E::ENTITY_ACTION | E::ELYTRA_GLIDE | E::UNEQUIP => 4,
        E::ENTITY_DISMOUNT | E::EQUIP => 5,
        E::ENTITY_INTERACT | E::SHEAR | E::ENTITY_MOUNT => 6,
        E::ENTITY_DAMAGE => 7,
        E::DRINK | E::EAT => 8,
        E::CONTAINER_CLOSE | E::BLOCK_CLOSE | E::BLOCK_DEACTIVATE | E::BLOCK_DETACH => 9,
        E::CONTAINER_OPEN | E::BLOCK_OPEN | E::BLOCK_ACTIVATE | E::BLOCK_ATTACH | E::PRIME_FUSE
        | E::NOTE_BLOCK_PLAY => 10,
        E::BLOCK_CHANGE => 11,
        E::BLOCK_DESTROY | E::FLUID_PICKUP => 12,
        E::BLOCK_PLACE | E::FLUID_PLACE => 13,
        E::ENTITY_PLACE | E::LIGHTNING_STRIKE | E::TELEPORT => 14,
        E::ENTITY_DIE | E::EXPLODE => 15,
        // The resonance events map to their own frequency.
        E::RESONATE_1 => 1,
        E::RESONATE_2 => 2,
        E::RESONATE_3 => 3,
        E::RESONATE_4 => 4,
        E::RESONATE_5 => 5,
        E::RESONATE_6 => 6,
        E::RESONATE_7 => 7,
        E::RESONATE_8 => 8,
        E::RESONATE_9 => 9,
        E::RESONATE_10 => 10,
        E::RESONATE_11 => 11,
        E::RESONATE_12 => 12,
        E::RESONATE_13 => 13,
        E::RESONATE_14 => 14,
        E::RESONATE_15 => 15,
        _ => NO_VIBRATION_FREQUENCY,
    }
}

/// `VibrationSystem.RESONANCE_EVENTS` + `getResonanceEventByFrequency`
/// (`VibrationSystem`).
pub fn get_resonance_event_by_frequency(vibration_frequency: u8) -> GameEvent {
    match vibration_frequency {
        1 => GameEvent::RESONATE_1,
        2 => GameEvent::RESONATE_2,
        3 => GameEvent::RESONATE_3,
        4 => GameEvent::RESONATE_4,
        5 => GameEvent::RESONATE_5,
        6 => GameEvent::RESONATE_6,
        7 => GameEvent::RESONATE_7,
        8 => GameEvent::RESONATE_8,
        9 => GameEvent::RESONATE_9,
        10 => GameEvent::RESONATE_10,
        11 => GameEvent::RESONATE_11,
        12 => GameEvent::RESONATE_12,
        13 => GameEvent::RESONATE_13,
        14 => GameEvent::RESONATE_14,
        _ => GameEvent::RESONATE_15,
    }
}

/// `VibrationSystem.getRedstoneStrengthForDistance`
/// (`VibrationSystem`):
/// `max(1, 15 - Mth.floor(15.0 / listenerRadius * distance))`.
pub fn get_redstone_strength_for_distance(distance: f32, listener_radius: i32) -> i32 {
    let power_scale = 15.0 / listener_radius as f64;
    let sub = (power_scale * distance as f64).floor() as i32;
    (15 - sub).max(1)
}

/// `VibrationInfo` (`VibrationInfo`) — one scheduled vibration. Vanilla keeps the source
/// and the projectile owner as UUIDs and resolves the live entities at receive time
/// (`getEntity`/`getProjectileOwner`). The port keeps both halves: the runtime id captured
/// at schedule time (`None` once the vibration is loaded from a save) and the UUID the save writes.
#[derive(Clone, Copy, Debug)]
pub struct VibrationInfo {
    /// `VibrationInfo.gameEvent`.
    pub game_event: GameEvent,
    /// `VibrationInfo.distance` — `origin.distanceTo(dest)` as `float`
    /// (`VibrationSystem`).
    pub distance: f32,
    /// `VibrationInfo.pos` — the event origin.
    pub pos: Vec3,
    /// `VibrationInfo.entity` — the source's runtime id as scheduled.
    pub source: Option<EntityId>,
    /// `VibrationInfo.uuid` — the source's UUID, the saved identity.
    pub source_uuid: Option<Uuid>,
    /// The projectile owner's runtime id as scheduled (`getProjectileOwner`).
    pub projectile_owner: Option<EntityId>,
    /// `VibrationInfo.projectileOwnerUuid` — the owner's saved UUID.
    pub projectile_owner_uuid: Option<Uuid>,
}

impl VibrationInfo {
    /// `VibrationInfo.CODEC` — the `listener`-tag shape:
    /// `game_event` (registry id), `distance`, `pos` (`[x, y, z]`),
    /// optional `source`/`projectile_owner` (the saved UUIDs, `UUIDUtil.CODEC` int arrays).
    pub fn to_nbt(self) -> Compound {
        let mut tag = Compound::new();
        tag.insert("game_event", Tag::String(self.game_event.name().to_string()));
        tag.insert("distance", Tag::Float(self.distance));
        tag.insert(
            "pos",
            Tag::List(mc_nbt::List::from(vec![
                Tag::Double(self.pos.x),
                Tag::Double(self.pos.y),
                Tag::Double(self.pos.z),
            ])),
        );
        if let Some(u) = self.source_uuid {
            tag.insert("source", uuid_tag(u));
        }
        if let Some(u) = self.projectile_owner_uuid {
            tag.insert("projectile_owner", uuid_tag(u));
        }
        tag
    }

    /// The `VibrationInfo.CODEC` decode half (`lenientOptionalFieldOf` semantics: a missing
    /// `source`/`projectile_owner` reads `None`). A loaded vibration has no runtime id: its
    /// entities are found again by UUID when it is received ([`LevelAccess::entity_eid_by_uuid`]).
    pub fn from_nbt(tag: &Compound) -> Option<Self> {
        let name = tag.get_str("game_event")?;
        // The event name must resolve to the registry's `&'static str`.
        let id = mc_data::registry::protocol_id("minecraft:game_event", name)?;
        let game_event = GameEvent(mc_data::registry::entry_name("minecraft:game_event", id)?);
        let distance = match tag.get("distance") {
            Some(Tag::Float(f)) => *f,
            Some(Tag::Double(d)) => *d as f32,
            _ => return None,
        };
        let pos = match tag.get("pos") {
            Some(Tag::List(v)) if v.0.len() == 3 => {
                Vec3::new(nbt_f64(&v.0[0])?, nbt_f64(&v.0[1])?, nbt_f64(&v.0[2])?)
            }
            _ => return None,
        };
        Some(Self {
            game_event,
            distance,
            pos,
            source: None,
            source_uuid: tag.get("source").and_then(tag_uuid),
            projectile_owner: None,
            projectile_owner_uuid: tag.get("projectile_owner").and_then(tag_uuid),
        })
    }
}

fn nbt_f64(t: &Tag) -> Option<f64> {
    match t {
        Tag::Double(d) => Some(*d),
        Tag::Float(f) => Some(*f as f64),
        Tag::Int(i) => Some(*i as f64),
        Tag::Long(l) => Some(*l as f64),
        _ => None,
    }
}

fn nbt_i32(t: &Tag) -> Option<EntityId> {
    match t {
        Tag::Int(i) => Some(*i),
        Tag::Long(l) => Some(*l as i32),
        _ => None,
    }
}

/// `UUIDUtil.uuidToIntArray`: msb high, msb low, lsb high, lsb low. This is the shape `source` and
/// `projectile_owner` take in a saved `VibrationInfo` (`UUIDUtil.CODEC`, `VibrationInfo`).
fn uuid_tag(uuid: Uuid) -> Tag {
    let v = uuid.as_u128();
    Tag::IntArray(vec![(v >> 96) as u32 as i32, (v >> 64) as u32 as i32, (v >> 32) as u32 as i32, v as u32 as i32])
}

/// The inverse of [`uuid_tag`] (`UUIDUtil.uuidFromIntArray`, `UUIDUtil`).
fn tag_uuid(tag: &Tag) -> Option<Uuid> {
    let Tag::IntArray(words) = tag else { return None };
    if words.len() != 4 {
        return None;
    }
    Some(Uuid::from_u128(words.iter().fold(0u128, |bits, &w| (bits << 32) | w as u32 as u128)))
}

/// `VibrationSelector` (`VibrationSelector`) — at most one
/// candidate per game tick: a candidate from another tick never replaces
/// one from this tick (`shouldReplaceVibration`); within a tick
/// the closer vibration wins, and on equal distance the higher frequency.
#[derive(Clone, Debug, Default)]
pub struct VibrationSelector {
    /// `currentVibrationData` — `VibrationEvent(event, tick)`.
    current: Option<(VibrationInfo, i64)>,
}

impl VibrationSelector {
    /// `addCandidate`.
    pub fn add_candidate(&mut self, new: VibrationInfo, tick_time: i64) {
        if self.should_replace(new, tick_time) {
            self.current = Some((new, tick_time));
        }
    }

    /// `shouldReplaceVibration`.
    fn should_replace(&self, new: VibrationInfo, tick_time: i64) -> bool {
        let Some((previous, previous_tick)) = self.current else {
            return true;
        };
        if tick_time != previous_tick {
            return false;
        }
        if new.distance < previous.distance {
            true
        } else if new.distance > previous.distance {
            false
        } else {
            get_game_event_frequency(new.game_event) > get_game_event_frequency(previous.game_event)
        }
    }

    /// `chosenCandidate` — only a candidate scheduled before
    /// `time` may be chosen (never the same tick it was added).
    pub fn chosen_candidate(&self, time: i64) -> Option<VibrationInfo> {
        self.current
            .filter(|(_, tick)| *tick < time)
            .map(|(info, _)| info)
    }

    /// `startOver`.
    pub fn start_over(&mut self) {
        self.current = None;
    }

    /// The `VibrationSelector.CODEC` shape: `event` +
    /// `tick` (`-1` when empty).
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        match &self.current {
            Some((info, tick)) => {
                tag.insert("event", Tag::Compound(info.to_nbt()));
                tag.insert("tick", Tag::Long(*tick));
            }
            None => {
                tag.insert("tick", Tag::Long(-1));
            }
        }
        tag
    }

    pub fn from_nbt(tag: &Compound) -> Self {
        let event = tag.get_compound("event").and_then(VibrationInfo::from_nbt);
        let tick = match tag.get("tick") {
            Some(Tag::Long(l)) => *l,
            _ => -1,
        };
        Self {
            current: event.map(|e| (e, tick)).filter(|(_, tick)| *tick >= 0),
        }
    }
}

/// `VibrationSystem.Data` (`VibrationSystem`) — the vibration
/// system state one listener owns.
#[derive(Clone, Debug, Default)]
pub struct VibrationData {
    /// `currentVibration` — the travelling vibration.
    pub current: Option<VibrationInfo>,
    /// `travelTimeInTicks`.
    pub travel_time_in_ticks: i32,
    /// `selectionStrategy`.
    pub selector: VibrationSelector,
    /// `reloadVibrationParticle` — particle-only state; kept for
    /// the NBT round-trip, no particle is sent.
    pub reload_vibration_particle: bool,
}

impl VibrationData {
    /// True when no vibration is travelling, no candidate is queued, and no
    /// reload-particle state needs ticking. Idle sensors/shriekers skip
    /// `should_tick_block_entity_at` and `block_state` lookups completely.
    #[inline]
    pub fn is_idle(&self) -> bool {
        self.current.is_none()
            && self.travel_time_in_ticks <= 0
            && self.selector.current.is_none()
            && !self.reload_vibration_particle
    }

    /// `Data.CODEC` over the `listener` NBT tag
    /// (`NBT_TAG_KEY`).
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        if let Some(current) = self.current {
            tag.insert("event", Tag::Compound(current.to_nbt()));
        }
        tag.insert("selector", Tag::Compound(self.selector.to_nbt()));
        tag.insert("event_delay", Tag::Int(self.travel_time_in_ticks));
        tag
    }

    /// `Data.CODEC`'s decode (`lenientOptionalFieldOf("event")` +
    /// `optionalAlwaysPresentFieldOf("event_delay", 0)`).
    pub fn from_nbt(tag: &Compound) -> Self {
        Self {
            current: tag.get_compound("event").and_then(VibrationInfo::from_nbt),
            travel_time_in_ticks: tag.get("event_delay").and_then(nbt_i32).unwrap_or(0),
            selector: tag
                .get_compound("selector")
                .map(VibrationSelector::from_nbt)
                .unwrap_or_default(),
            reload_vibration_particle: true,
        }
    }

    /// `getTravelTimeInTicks`/`setTravelTimeInTicks`.
    pub fn travel_time(&self) -> i32 {
        self.travel_time_in_ticks
    }

    pub fn set_travel_time(&mut self, ticks: i32) {
        self.travel_time_in_ticks = ticks;
    }

    /// `decrementTravelTime` — `max(0, travel - 1)`.
    pub fn decrement_travel_time(&mut self) {
        self.travel_time_in_ticks = (self.travel_time_in_ticks - 1).max(0);
    }
}

/// `VibrationSystem.User` (`VibrationSystem`) — the listener's
/// policy half (the sculk-sensor `VibrationUser`, `SculkSensorBlockEntity
///  Java`). `on_receive_vibration` needs the host's block pipeline
/// (`SculkSensorBlock.activate`), so it takes a `LevelAccess`.
pub trait User {
    /// `getListenerRadius`.
    fn listener_radius(&self) -> i32;
    /// `getPositionSource`.
    fn position_source(&self) -> crate::game_event::PositionSource;
    /// `canReceiveVibration`.
    fn can_receive_vibration(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        ctx: &GameEventCtx,
    ) -> bool;
    /// `canReceiveVibration` with the post-time source flags — the shrieker's
    /// `tryGetPlayer(context.sourceEntity())` gate
    /// (`SculkShriekerBlockEntity`). The default ignores them.
    fn can_receive_vibration_from(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        ctx: &GameEventCtx,
        source: Option<SourceFlags>,
    ) -> bool {
        let _ = source;
        self.can_receive_vibration(world, pos, event, ctx)
    }
    /// `onReceiveVibration` — `source_entity`/
    /// `projectile_owner` are the resolved entity ids (vanilla's live
    /// `Entity` handles).
    fn on_receive_vibration<A: crate::access::LevelAccess>(
        &self,
        access: &mut A,
        pos: BlockPos,
        event: GameEvent,
        source_entity: Option<EntityId>,
        projectile_owner: Option<EntityId>,
        receiving_distance: f32,
    );
    /// `onDataChanged` — `setChanged`; the port persists BE
    /// state at chunk unload (beehive convention), so the default no-op is
    /// exact.
    fn on_data_changed(&self) {}
    /// `getListenableEvents` — `GameEventTags.VIBRATIONS`.
    fn listenable_events(&self) -> &'static str {
        "minecraft:vibrations"
    }
    /// `canTriggerAvoidVibration` — whether this listener's
    /// sneak suppression raises `AVOID_VIBRATION`
    /// (`SculkSensorBlockEntity`, `Warden`).
    fn can_trigger_avoid_vibration(&self) -> bool {
        false
    }
    /// `requiresAdjacentChunksToBeTicking`.
    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        false
    }
    /// `calculateTravelTimeInTicks` — `Mth.floor(distance)`.
    fn calculate_travel_time_in_ticks(&self, distance_to_destination: f32) -> i32 {
        distance_to_destination.floor() as i32
    }

    /// `isValidVibration` (`VibrationSystem`) over the
    /// post-time [`SourceFlags`]: the event must be in
    /// [`User::listenable_events`]; a source entity that is a spectator,
    /// stepping carefully on an `#minecraft:ignore_vibrations_sneaking`
    /// event, or `dampensVibrations` is rejected
    /// (`Entity`); an affected state in
    /// `#minecraft:dampens_vibrations` is rejected.
    ///
    /// The sneak branch is also where `AVOID_VIBRATION` fires
    /// : a listener whose [`User::can_trigger_avoid_vibration`]
    /// is true queues the sneaking player in
    /// [`World::avoid_vibration_sources`] (the advancement itself lives in
    /// the host; the per-level drain fires it).
    fn is_valid_vibration(
        &self,
        world: &mut World,
        event: GameEvent,
        ctx: &GameEventCtx,
        source: Option<SourceFlags>,
    ) -> bool {
        if !event.is(self.listenable_events()) {
            return false;
        }
        if let Some(flags) = source {
            // Vanilla excludes spectators (VibrationSystem);
            // SuperVanish's NoSculkSensorDetection excludes vanished players before the sneak criterion too.
            if flags.ignores_vibrations {
                return false;
            }
            if flags.stepping_carefully && event.is("minecraft:ignore_vibrations_sneaking") {
                // `canTriggerAvoidVibration() && sourceEntity instanceof
                // ServerPlayer` → `AVOID_VIBRATION.trigger(player)`.
                if self.can_trigger_avoid_vibration() && flags.player {
                    if let Some(src) = ctx.source {
                        world.avoid_vibration_sources.push(src);
                    }
                }
                return false;
            }
            if flags.dampens_vibrations {
                return false;
            }
        }
        match ctx.affected {
            Some(state) => !state.is_in_tag("minecraft:dampens_vibrations"),
            None => true,
        }
    }
}

/// `VibrationSystem.Listener.handleGameEvent`
/// (`VibrationSystem`) — the delivery half of a vibration
/// listener: validity + `User::canReceiveVibration` + occlusion, then
/// `scheduleVibration` into the selector. `source` carries
/// the post-time [`SourceFlags`] of `ctx.source`.
pub fn handle_game_event<U: User>(
    world: &mut World,
    data: &mut VibrationData,
    user: &U,
    event: GameEvent,
    ctx: &GameEventCtx,
    source: Option<SourceFlags>,
    source_position: Vec3,
    game_time: i64,
) -> bool {
    if data.current.is_some() {
        return false;
    }
    if !user.is_valid_vibration(world, event, ctx, source) {
        return false;
    }
    let destination = user.position_source().position();
    let source_block = BlockPos::new(
        source_position.x.floor() as i32,
        source_position.y.floor() as i32,
        source_position.z.floor() as i32,
    );
    if !user.can_receive_vibration_from(world, source_block, event, ctx, source) {
        return false;
    }
    if is_occluded(|p| world.block_state(p), source_position, destination) {
        return false;
    }
    schedule_vibration(data, user, event, ctx, source_position, destination, source, game_time);
    true
}

/// `VibrationSystem.Listener.forceScheduleVibration`
/// (`VibrationSystem`) — `SculkSensorBlock.stepOn`'s
/// same-cell STEP shortcut (`SculkSensorBlock`): no
/// validity/occlusion checks.
pub fn force_schedule_vibration<U: User>(
    data: &mut VibrationData,
    user: &U,
    event: GameEvent,
    ctx: &GameEventCtx,
    origin: Vec3,
    source: Option<SourceFlags>,
    game_time: i64,
) {
    let destination = user.position_source().position();
    schedule_vibration(data, user, event, ctx, origin, destination, source, game_time);
}

/// `VibrationSystem.Listener.scheduleVibration` (`VibrationSystem`):
/// `selectionStrategy.addCandidate(new VibrationInfo(event, (float) origin.distanceTo(dest), origin,
/// context.sourceEntity()), level.getGameTime())`. The source's UUID and its projectile owner are the
/// post-time [`SourceFlags`] (`VibrationInfo`).
fn schedule_vibration<U: User>(
    data: &mut VibrationData,
    user: &U,
    event: GameEvent,
    ctx: &GameEventCtx,
    origin: Vec3,
    dest: Vec3,
    source: Option<SourceFlags>,
    game_time: i64,
) {
    let _ = user;
    let distance = ((origin.x - dest.x).powi(2)
        + (origin.y - dest.y).powi(2)
        + (origin.z - dest.z).powi(2))
    .sqrt();
    let flags = source.unwrap_or_default();
    let info = VibrationInfo {
        game_event: event,
        distance: distance as f32,
        pos: origin,
        source: ctx.source,
        source_uuid: flags.uuid,
        projectile_owner: flags.projectile_owner,
        projectile_owner_uuid: flags.projectile_owner_uuid,
    };
    data.selector.add_candidate(info, game_time);
}

/// `VibrationSystem.Listener.distanceBetweenInBlocks` —
/// `sqrt(origin.distSqr(dest))` as `float`.
pub fn distance_between_in_blocks(origin: BlockPos, dest: BlockPos) -> f32 {
    let (dx, dy, dz) = (
        (origin.x - dest.x) as f64,
        (origin.y - dest.y) as f64,
        (origin.z - dest.z) as f64,
    );
    (dx * dx + dy * dy + dz * dz).sqrt() as f32
}

/// `VibrationSystem.Listener.isOccluded`: from the block
/// centres, six rays nudged `9.999999747378752E-6` along each direction
/// must each hit a `#minecraft:occludes_vibration_signals` block
/// (`level.isBlockInLine(ClipBlockStateContext(...)).getType() ==
/// HitResult.Type.BLOCK`) — one open ray means "not occluded".
pub fn is_occluded(
    block_state: impl Fn(BlockPos) -> BlockState,
    origin: Vec3,
    dest: Vec3,
) -> bool {
    let from = Vec3::new(
        origin.x.floor() + 0.5,
        origin.y.floor() + 0.5,
        origin.z.floor() + 0.5,
    );
    let to = Vec3::new(dest.x.floor() + 0.5, dest.y.floor() + 0.5, dest.z.floor() + 0.5);
    const NUDGE: f64 = 9.999999747378752E-6;
    for (dx, dy, dz) in [
        (1.0, 0.0, 0.0),
        (-1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0),
        (0.0, -1.0, 0.0),
        (0.0, 0.0, 1.0),
        (0.0, 0.0, -1.0),
    ] {
        let nudged = Vec3::new(from.x + dx * NUDGE, from.y + dy * NUDGE, from.z + dz * NUDGE);
        if block_line_hit(&block_state, nudged, to).is_none() {
            return false;
        }
    }
    true
}

/// `Level.isBlockInLine(ClipBlockStateContext)` — the first cell along
/// `from → to` whose state is `#minecraft:occludes_vibration_signals`
/// (`ClipBlockStateContext`'s `isTargetBlock` predicate), or `None`.
/// Amanatides-Woo voxel traversal, half-open at the far end.
fn block_line_hit(
    block_state: &impl Fn(BlockPos) -> BlockState,
    from: Vec3,
    to: Vec3,
) -> Option<BlockPos> {
    let mut x = from.x.floor() as i32;
    let mut y = from.y.floor() as i32;
    let mut z = from.z.floor() as i32;
    let end = BlockPos::new(to.x.floor() as i32, to.y.floor() as i32, to.z.floor() as i32);
    let (dx, dy, dz) = (to.x - from.x, to.y - from.y, to.z - from.z);
    let (step_x, step_y, step_z) = (dx.signum() as i32, dy.signum() as i32, dz.signum() as i32);
    let (t_delta_x, t_delta_y, t_delta_z) = (
        if dx == 0.0 { f64::INFINITY } else { (1.0 / dx).abs() },
        if dy == 0.0 { f64::INFINITY } else { (1.0 / dy).abs() },
        if dz == 0.0 { f64::INFINITY } else { (1.0 / dz).abs() },
    );
    let mut t_max_x = boundary_t(from.x, dx, x, step_x);
    let mut t_max_y = boundary_t(from.y, dy, y, step_y);
    let mut t_max_z = boundary_t(from.z, dz, z, step_z);
    loop {
        let pos = BlockPos::new(x, y, z);
        if block_state(pos).is_in_tag("minecraft:occludes_vibration_signals") {
            return Some(pos);
        }
        if pos == end {
            return None;
        }
        if t_max_x <= t_max_y && t_max_x <= t_max_z {
            if x == end.x && step_x != 0 && t_max_x.is_infinite() {
                return None;
            }
            x += step_x;
            t_max_x += t_delta_x;
        } else if t_max_y <= t_max_z {
            y += step_y;
            t_max_y += t_delta_y;
        } else {
            z += step_z;
            t_max_z += t_delta_z;
        }
        if x == end.x && y == end.y && z == end.z {
            // The destination cell is tested (and ends the walk).
            let pos = BlockPos::new(x, y, z);
            return if block_state(pos).is_in_tag("minecraft:occludes_vibration_signals") {
                Some(pos)
            } else {
                None
            };
        }
    }
}

/// Distance along `axis` to the next voxel boundary from `origin`.
fn boundary_t(origin: f64, delta: f64, cell: i32, step: i32) -> f64 {
    if delta == 0.0 {
        return f64::INFINITY;
    }
    let next_boundary = if step > 0 {
        (cell + 1) as f64
    } else {
        cell as f64
    };
    ((next_boundary - origin) / delta).abs()
}

/// `VibrationSystem.Ticker.tick` (`VibrationSystem`): pick
/// the chosen candidate (setting the travel time and clearing the
/// selector — `trySelectAndScheduleVibration`), decrement the
/// travel time, and deliver at zero (`receiveVibration`).
/// Returns true when `User::on_data_changed` ran (`hasChanged`).
pub fn tick<A: crate::access::LevelAccess, U: User>(
    access: &mut A,
    data: &mut VibrationData,
    user: &U,
) -> bool {
    if data.current.is_none() {
        try_select_and_schedule(access, data, user);
    }
    let Some(current) = data.current else {
        return false;
    };
    let mut has_changed = data.travel_time_in_ticks > 0;
    // `tryReloadVibrationParticle` — particle-only, no-op.
    data.decrement_travel_time();
    if data.travel_time_in_ticks <= 0 {
        // The sensor's click is the source's: a viewer that hides the source hears none of it (`Level::acting`).
        let prev = access.set_acting(current.source);
        has_changed = receive_vibration(access, data, user, current);
        access.set_acting(prev);
    }
    if has_changed {
        user.on_data_changed();
    }
    has_changed
}

/// `trySelectAndScheduleVibration` — the chosen candidate
/// becomes the travelling vibration with `calculateTravelTimeInTicks`
/// travel; the `sendParticles(VibrationParticleOption)` cue is unmodelled.
fn try_select_and_schedule<A: crate::access::LevelAccess, U: User>(
    access: &mut A,
    data: &mut VibrationData,
    user: &U,
) {
    let game_time = access.world_ticks().game_time();
    if let Some(info) = data.selector.chosen_candidate(game_time) {
        data.set_travel_time(user.calculate_travel_time_in_ticks(info.distance));
        data.current = Some(info);
        user.on_data_changed();
        data.selector.start_over();
    }
}

/// `receiveVibration` — the adjacent-ticking-chunk gate, then
/// `User::on_receive_vibration` and the `currentVibration` clear.
fn receive_vibration<A: crate::access::LevelAccess, U: User>(
    access: &mut A,
    data: &mut VibrationData,
    user: &U,
    current: VibrationInfo,
) -> bool {
    let origin = BlockPos::new(
        current.pos.x.floor() as i32,
        current.pos.y.floor() as i32,
        current.pos.z.floor() as i32,
    );
    let destination = user.position_source().position();
    let dest = BlockPos::new(
        destination.x.floor() as i32,
        destination.y.floor() as i32,
        destination.z.floor() as i32,
    );
    if user.requires_adjacent_chunks_to_be_ticking()
        && !are_adjacent_chunks_ticking(access, dest)
    {
        return false;
    }
    // `VibrationInfo.getEntity` / `getProjectileOwner` (`VibrationInfo`): the live ids as
    // scheduled, else the saved UUID resolved on this level (a vibration loaded from a save).
    let source = current.source.or_else(|| current.source_uuid.and_then(|u| access.entity_eid_by_uuid(u)));
    let projectile_owner = current
        .projectile_owner
        .or_else(|| current.projectile_owner_uuid.and_then(|u| access.entity_eid_by_uuid(u)));
    user.on_receive_vibration(
        access,
        origin,
        current.game_event,
        source,
        projectile_owner,
        distance_between_in_blocks(origin, dest),
    );
    data.current = None;
    true
}

/// `areAdjacentChunksTicking` — the listener's 3x3 chunk
/// neighbourhood must be ticking (`shouldTickBlocksAt`) and resident
/// (`getChunkNow`).
fn are_adjacent_chunks_ticking<A: crate::access::LevelAccess>(
    access: &A,
    listener_pos: BlockPos,
) -> bool {
    let (cx, cz) = (listener_pos.x >> 4, listener_pos.z >> 4);
    let world = access.world();
    for x in (cx - 1)..=(cx + 1) {
        for z in (cz - 1)..=(cz + 1) {
            let cp = mc_data::math::ChunkPos::new(x, z);
            // `Level.shouldTickBlocksAt` — the chunk is block-ticking
            // (`ticks::chunk_is_block_ticking`, `DistanceManager
            // .inBlockTickingRange`) and resident (`getChunkNow`).
            let ticking = crate::ticks::chunk_is_block_ticking(access, cp);
            if !ticking || !world.chunks.contains_key(&cp) {
                return false;
            }
        }
    }
    true
}

impl World {
    /// `CriteriaTriggers.AVOID_VIBRATION` sources queued by
    /// [`User::is_valid_vibration`]'s sneak branch — drained per level by the
    /// host (`gameplay::sculk_sensor::tick`) and fired for players.
    pub fn take_avoid_vibration_sources(&mut self) -> Vec<EntityId> {
        std::mem::take(&mut self.avoid_vibration_sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VibrationSystem` — the frequency table.
    #[test]
    fn frequency_table() {
        assert_eq!(get_game_event_frequency(GameEvent::STEP), 1);
        assert_eq!(get_game_event_frequency(GameEvent::SWIM), 1);
        assert_eq!(get_game_event_frequency(GameEvent::FLAP), 1);
        assert_eq!(get_game_event_frequency(GameEvent::PROJECTILE_LAND), 2);
        assert_eq!(get_game_event_frequency(GameEvent::HIT_GROUND), 2);
        assert_eq!(get_game_event_frequency(GameEvent::BOUNCE), 2);
        assert_eq!(get_game_event_frequency(GameEvent::ITEM_INTERACT_FINISH), 3);
        assert_eq!(get_game_event_frequency(GameEvent::ENTITY_ACTION), 4);
        assert_eq!(get_game_event_frequency(GameEvent::EQUIP), 5);
        assert_eq!(get_game_event_frequency(GameEvent::ENTITY_INTERACT), 6);
        assert_eq!(get_game_event_frequency(GameEvent::ENTITY_DAMAGE), 7);
        assert_eq!(get_game_event_frequency(GameEvent::DRINK), 8);
        assert_eq!(get_game_event_frequency(GameEvent::CONTAINER_CLOSE), 9);
        assert_eq!(get_game_event_frequency(GameEvent::BLOCK_ACTIVATE), 10);
        assert_eq!(get_game_event_frequency(GameEvent::BLOCK_CHANGE), 11);
        assert_eq!(get_game_event_frequency(GameEvent::BLOCK_DESTROY), 12);
        assert_eq!(get_game_event_frequency(GameEvent::BLOCK_PLACE), 13);
        assert_eq!(get_game_event_frequency(GameEvent::ENTITY_PLACE), 14);
        assert_eq!(get_game_event_frequency(GameEvent::ENTITY_DIE), 15);
        assert_eq!(get_game_event_frequency(GameEvent::EXPLODE), 15);
        // Unlisted events (`SHRIEK`, `SCULK_SENSOR_TENDRILS_CLICKING`).
        assert_eq!(get_game_event_frequency(GameEvent::SHRIEK), 0);
        assert_eq!(get_game_event_frequency(GameEvent::SCULK_SENSOR_TENDRILS_CLICKING), 0);
    }

    /// `getResonanceEventByFrequency` round-trips.
    #[test]
    fn resonance_round_trip() {
        for f in 1..=15u8 {
            let ev = get_resonance_event_by_frequency(f);
            assert_eq!(get_game_event_frequency(ev), f);
        }
    }

    /// `getRedstoneStrengthForDistance`.
    #[test]
    fn redstone_strength() {
        // radius 8: 15 - floor(1.875 * d), clamped to >= 1.
        assert_eq!(get_redstone_strength_for_distance(0.0, 8), 15);
        assert_eq!(get_redstone_strength_for_distance(0.9, 8), 14);
        assert_eq!(get_redstone_strength_for_distance(4.0, 8), 8);
        assert_eq!(get_redstone_strength_for_distance(8.0, 8), 1);
        // radius 16 halves the slope (15 - floor(0.9375 * d)).
        assert_eq!(get_redstone_strength_for_distance(4.0, 16), 12);
        assert_eq!(get_redstone_strength_for_distance(16.0, 16), 1);
    }

    /// `calculateTravelTimeInTicks` = `Mth.floor(distance)`.
    #[test]
    fn travel_time_floors() {
        struct U;
        impl User for U {
            fn listener_radius(&self) -> i32 {
                8
            }
            fn position_source(&self) -> crate::game_event::PositionSource {
                crate::game_event::PositionSource::Block(BlockPos::ZERO)
            }
            fn can_receive_vibration(
                &self,
                _world: &World,
                _pos: BlockPos,
                _event: GameEvent,
                _ctx: &GameEventCtx,
            ) -> bool {
                true
            }
            fn on_receive_vibration<A: crate::access::LevelAccess>(
                &self,
                _access: &mut A,
                _pos: BlockPos,
                _event: GameEvent,
                _source_entity: Option<EntityId>,
                _projectile_owner: Option<EntityId>,
                _receiving_distance: f32,
            ) {
            }
        }
        assert_eq!(U.calculate_travel_time_in_ticks(7.9), 7);
        assert_eq!(U.calculate_travel_time_in_ticks(1.0), 1);
    }

    /// `VibrationSelector.shouldReplaceVibration`.
    #[test]
    fn selector_replacement_rules() {
        let info = |d: f32, ev: GameEvent| VibrationInfo {
            game_event: ev,
            distance: d,
            pos: Vec3::ZERO,
            source: None,
            source_uuid: None,
            projectile_owner: None,
            projectile_owner_uuid: None,
        };
        let mut sel = VibrationSelector::default();
        // Empty → always replace.
        sel.add_candidate(info(5.0, GameEvent::STEP), 100);
        // A candidate from another tick never replaces a same-tick one.
        sel.add_candidate(info(1.0, GameEvent::STEP), 101);
        assert_eq!(sel.chosen_candidate(102).unwrap().distance, 5.0);
        // Same tick: closer wins.
        sel.add_candidate(info(3.0, GameEvent::STEP), 100);
        assert_eq!(sel.chosen_candidate(102).unwrap().distance, 3.0);
        // Same tick: farther loses.
        sel.add_candidate(info(9.0, GameEvent::STEP), 100);
        assert_eq!(sel.chosen_candidate(102).unwrap().distance, 3.0);
        // Same tick, same distance: higher frequency wins.
        sel.add_candidate(info(3.0, GameEvent::BLOCK_PLACE), 100);
        assert_eq!(
            sel.chosen_candidate(102).unwrap().game_event,
            GameEvent::BLOCK_PLACE
        );
        sel.add_candidate(info(3.0, GameEvent::STEP), 100);
        assert_eq!(
            sel.chosen_candidate(102).unwrap().game_event,
            GameEvent::BLOCK_PLACE
        );
        // `chosenCandidate` refuses the scheduling tick (`tick < time`).
        let mut same = VibrationSelector::default();
        same.add_candidate(info(1.0, GameEvent::STEP), 100);
        assert!(same.chosen_candidate(100).is_none());
        assert!(same.chosen_candidate(101).is_some());
    }

    /// `isOccluded` — wool is `#minecraft:occludes_vibration_signals`
    /// (26.2 `tags.json`), and one open ray means "not occluded".
    #[test]
    fn occlusion_rays() {
        let wool = mc_data::block::Block::from_name("minecraft:white_wool").unwrap().default_state();
        let air = BlockState::AIR;
        let wall = |p: BlockPos| {
            if p.x == 0 && p.z == 0 && (1..=3).contains(&p.y) {
                wool
            } else {
                air
            }
        };
        // A 3-tall wool wall between two cells 4 apart.
        assert!(is_occluded(
            wall,
            Vec3::new(0.5, 2.5, -2.5),
            Vec3::new(0.5, 2.5, 2.5)
        ));
        // A single wool block ON the line still closes every ray (the six
        // nudges only diverge the voxel walk, they do not step around a
        // mid-line block) — the "sensor behind one wool" case.
        let one = |p: BlockPos| {
            if p == BlockPos::new(0, 2, 0) {
                wool
            } else {
                air
            }
        };
        assert!(is_occluded(one, Vec3::new(0.5, 2.5, -2.5), Vec3::new(0.5, 2.5, 2.5)));
        // A wool cell beside the line leaves the rays open.
        let beside = |p: BlockPos| {
            if p == BlockPos::new(1, 2, 0) {
                wool
            } else {
                air
            }
        };
        assert!(!is_occluded(beside, Vec3::new(0.5, 2.5, -2.5), Vec3::new(0.5, 2.5, 2.5)));
        // Nothing at all.
        assert!(!is_occluded(|_| air, Vec3::new(0.5, 2.5, -2.5), Vec3::new(0.5, 2.5, 2.5)));
    }

    /// `Data.CODEC`/`VibrationInfo.CODEC`/`VibrationSelector.CODEC`
    /// round-trips (`VibrationSystem`).
    #[test]
    fn data_nbt_round_trip() {
        let mut data = VibrationData::default();
        let source = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let info = VibrationInfo {
            game_event: GameEvent::STEP,
            distance: 3.5,
            pos: Vec3::new(1.0, 2.0, 3.0),
            source: Some(7),
            source_uuid: Some(source),
            projectile_owner: None,
            projectile_owner_uuid: None,
        };
        data.selector.add_candidate(info, 42);
        data.current = Some(info);
        data.travel_time_in_ticks = 3;
        let tag = data.to_nbt();
        let back = VibrationData::from_nbt(&tag);
        assert_eq!(back.travel_time_in_ticks, 3);
        let cur = back.current.expect("current");
        assert_eq!(cur.game_event, GameEvent::STEP);
        assert_eq!(cur.distance, 3.5);
        // The runtime id is not saved: the source comes back as its UUID only.
        assert_eq!(cur.source, None);
        assert_eq!(cur.source_uuid, Some(source));
        let chosen = back.selector.chosen_candidate(43).expect("selector");
        assert_eq!(chosen.distance, 3.5);
        assert_eq!(chosen.source_uuid, Some(source));
    }

    /// `UUIDUtil.uuidToIntArray` / `uuidFromIntArray` (`UUIDUtil`): msb high, then msb low,
    /// lsb high, lsb low.
    #[test]
    fn uuid_tag_is_the_vanilla_int_array() {
        let u = Uuid::from_u128(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff);
        let Tag::IntArray(words) = uuid_tag(u) else { panic!("int array") };
        assert_eq!(words, vec![0x0011_2233, 0x4455_6677, 0x8899_aabbu32 as i32, 0xccdd_eeffu32 as i32]);
        assert_eq!(tag_uuid(&Tag::IntArray(words)), Some(u));
    }
}
