//! Game-event dispatch — port of `gameevent`
//! (26.2): `GameEvent`, `GameEvent.Context`/`GameEvent.ListenerInfo`
//! (`GameEvent`), `GameEventDispatcher`,
//! `GameEventListenerRegistry`, `EuclideanGameEventListenerRegistry`
//! and `GameEventListener`, with the block-side `PositionSource`
//! (`BlockPositionSource`).
//!
//! Vanilla's `ServerLevel.gameEvent(...)` (`ServerLevel`)
//! posts into the level's `GameEventDispatcher`, which scans the chunk
//! sections covering `notificationRadius` around the event, visits each
//! section's listener registry (`LevelChunk.getListenerRegistry`,
//! `LevelChunk`) and delivers: `BY_DISTANCE` listeners are
//! queued and sorted by recipient distance before delivery
//! (`GameEventDispatcher.handleGameEventMessagesInQueue`), the
//! rest are delivered inline.
//!
//! Listener lookup is per chunk section — never a scan over entities or
//! blocks: the registries live in [`World::game_event_listeners`], keyed by
//! `(chunk, sectionY)`, created on first `register` and dropped when the
//! last listener unregisters (`LevelChunk`).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};

use crate::access::LevelAccess;
use crate::state::World;
use crate::update::EntityId;

/// `GameEvent` (`GameEvent`) — a registry id from the 26.2 data
/// (`minecraft:game_event`, `registries.json`) plus its notification radius
/// (`GameEvent`, `DEFAULT_NOTIFICATION_RADIUS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GameEvent(pub &'static str);

impl GameEvent {
    pub const BLOCK_ACTIVATE: GameEvent = GameEvent("minecraft:block_activate");
    pub const BLOCK_ATTACH: GameEvent = GameEvent("minecraft:block_attach");
    pub const BLOCK_CHANGE: GameEvent = GameEvent("minecraft:block_change");
    pub const BLOCK_CLOSE: GameEvent = GameEvent("minecraft:block_close");
    pub const BLOCK_DEACTIVATE: GameEvent = GameEvent("minecraft:block_deactivate");
    pub const BLOCK_DESTROY: GameEvent = GameEvent("minecraft:block_destroy");
    pub const BLOCK_DETACH: GameEvent = GameEvent("minecraft:block_detach");
    pub const BLOCK_OPEN: GameEvent = GameEvent("minecraft:block_open");
    pub const BLOCK_PLACE: GameEvent = GameEvent("minecraft:block_place");
    pub const BOUNCE: GameEvent = GameEvent("minecraft:bounce");
    pub const CONTAINER_CLOSE: GameEvent = GameEvent("minecraft:container_close");
    pub const CONTAINER_OPEN: GameEvent = GameEvent("minecraft:container_open");
    pub const DRINK: GameEvent = GameEvent("minecraft:drink");
    pub const EAT: GameEvent = GameEvent("minecraft:eat");
    pub const ELYTRA_GLIDE: GameEvent = GameEvent("minecraft:elytra_glide");
    pub const ENTITY_DAMAGE: GameEvent = GameEvent("minecraft:entity_damage");
    pub const ENTITY_DIE: GameEvent = GameEvent("minecraft:entity_die");
    pub const ENTITY_DISMOUNT: GameEvent = GameEvent("minecraft:entity_dismount");
    pub const ENTITY_INTERACT: GameEvent = GameEvent("minecraft:entity_interact");
    pub const ENTITY_MOUNT: GameEvent = GameEvent("minecraft:entity_mount");
    pub const ENTITY_PLACE: GameEvent = GameEvent("minecraft:entity_place");
    pub const ENTITY_ACTION: GameEvent = GameEvent("minecraft:entity_action");
    pub const EQUIP: GameEvent = GameEvent("minecraft:equip");
    pub const EXPLODE: GameEvent = GameEvent("minecraft:explode");
    pub const FLAP: GameEvent = GameEvent("minecraft:flap");
    pub const FLUID_PICKUP: GameEvent = GameEvent("minecraft:fluid_pickup");
    pub const FLUID_PLACE: GameEvent = GameEvent("minecraft:fluid_place");
    pub const HIT_GROUND: GameEvent = GameEvent("minecraft:hit_ground");
    pub const INSTRUMENT_PLAY: GameEvent = GameEvent("minecraft:instrument_play");
    pub const ITEM_INTERACT_FINISH: GameEvent = GameEvent("minecraft:item_interact_finish");
    pub const ITEM_INTERACT_START: GameEvent = GameEvent("minecraft:item_interact_start");
    pub const JUKEBOX_PLAY: GameEvent = GameEvent("minecraft:jukebox_play");
    pub const JUKEBOX_STOP_PLAY: GameEvent = GameEvent("minecraft:jukebox_stop_play");
    pub const LIGHTNING_STRIKE: GameEvent = GameEvent("minecraft:lightning_strike");
    pub const NOTE_BLOCK_PLAY: GameEvent = GameEvent("minecraft:note_block_play");
    pub const PRIME_FUSE: GameEvent = GameEvent("minecraft:prime_fuse");
    pub const PROJECTILE_LAND: GameEvent = GameEvent("minecraft:projectile_land");
    pub const PROJECTILE_SHOOT: GameEvent = GameEvent("minecraft:projectile_shoot");
    pub const SCULK_SENSOR_TENDRILS_CLICKING: GameEvent =
        GameEvent("minecraft:sculk_sensor_tendrils_clicking");
    pub const SHEAR: GameEvent = GameEvent("minecraft:shear");
    pub const SHRIEK: GameEvent = GameEvent("minecraft:shriek");
    pub const SPLASH: GameEvent = GameEvent("minecraft:splash");
    pub const STEP: GameEvent = GameEvent("minecraft:step");
    pub const SWIM: GameEvent = GameEvent("minecraft:swim");
    pub const TELEPORT: GameEvent = GameEvent("minecraft:teleport");
    pub const UNEQUIP: GameEvent = GameEvent("minecraft:unequip");
    pub const RESONATE_1: GameEvent = GameEvent("minecraft:resonate_1");
    pub const RESONATE_2: GameEvent = GameEvent("minecraft:resonate_2");
    pub const RESONATE_3: GameEvent = GameEvent("minecraft:resonate_3");
    pub const RESONATE_4: GameEvent = GameEvent("minecraft:resonate_4");
    pub const RESONATE_5: GameEvent = GameEvent("minecraft:resonate_5");
    pub const RESONATE_6: GameEvent = GameEvent("minecraft:resonate_6");
    pub const RESONATE_7: GameEvent = GameEvent("minecraft:resonate_7");
    pub const RESONATE_8: GameEvent = GameEvent("minecraft:resonate_8");
    pub const RESONATE_9: GameEvent = GameEvent("minecraft:resonate_9");
    pub const RESONATE_10: GameEvent = GameEvent("minecraft:resonate_10");
    pub const RESONATE_11: GameEvent = GameEvent("minecraft:resonate_11");
    pub const RESONATE_12: GameEvent = GameEvent("minecraft:resonate_12");
    pub const RESONATE_13: GameEvent = GameEvent("minecraft:resonate_13");
    pub const RESONATE_14: GameEvent = GameEvent("minecraft:resonate_14");
    pub const RESONATE_15: GameEvent = GameEvent("minecraft:resonate_15");

    /// The registry id (`minecraft:step`).
    #[inline]
    pub fn name(self) -> &'static str {
        self.0
    }

    /// The `minecraft:game_event` registry id (`registries.json`).
    pub fn protocol_id(self) -> i32 {
        mc_data::registry::protocol_id("minecraft:game_event", self.0).unwrap_or(0)
    }

    /// `GameEvent.notificationRadius` (`GameEvent`): 16 unless
    /// the constructor said otherwise — `JUKEBOX_PLAY`/`JUKEBOX_STOP_PLAY`
    /// `register(name, 10)` and `SHRIEK` `register(name, 32)`
    /// .
    pub fn notification_radius(self) -> i32 {
        match self.0 {
            "minecraft:jukebox_play" | "minecraft:jukebox_stop_play" => 10,
            "minecraft:shriek" => 32,
            _ => 16,
        }
    }

    /// `Holder<GameEvent>.is(TagKey)` — tag membership from the 26.2 data
    /// (`minecraft:game_event` tags: `vibrations`,
    /// `ignore_vibrations_sneaking`, `allay_can_listen`, …).
    pub fn is(self, tag_name: &str) -> bool {
        let id = self.protocol_id();
        u16::try_from(id).ok().is_some_and(|id| {
            mc_data::tags::contains("minecraft:game_event", tag_name, id)
        })
    }
}

/// `GameEvent.Context` (`GameEvent`) — the emitting entity
/// (`Entity.gameEvent(event, sourceEntity)`, `Entity`) and
/// the affected block state (`Context.of(entity, state)`).
#[derive(Clone, Copy, Debug, Default)]
pub struct GameEventCtx {
    /// `Context.sourceEntity`.
    pub source: Option<EntityId>,
    /// `Context.affectedState`.
    pub affected: Option<BlockState>,
}

impl GameEventCtx {
    /// `GameEvent.Context.of(Entity)` (`GameEvent`).
    pub fn of_source(source: Option<EntityId>) -> Self {
        Self { source, affected: None }
    }

    /// `GameEvent.Context.of(BlockState)` (`GameEvent`).
    pub fn of_state(affected: Option<BlockState>) -> Self {
        Self { source: None, affected }
    }

    /// `GameEvent.Context.of(Entity, BlockState)`.
    pub fn of(source: Option<EntityId>, affected: Option<BlockState>) -> Self {
        Self { source, affected }
    }
}

/// The source-entity flags `VibrationSystem.User.isValidVibration`
/// (`VibrationSystem`) reads at delivery time:
/// `Entity.isSpectator` (`Entity`),
/// `Entity.isSteppingCarefully` = `isShiftKeyDown` and
/// `Entity.dampensVibrations` (overridden by `ItemEntity`
///  and `Warden`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SourceFlags {
    /// Spectators and vanished players do not emit vibrations.
    pub ignores_vibrations: bool,
    pub stepping_carefully: bool,
    pub dampens_vibrations: bool,
    /// `source instanceof ServerPlayer` — the shrieker's `tryGetPlayer` gate
    /// (`SculkShriekerBlockEntity`, direct source only).
    pub player: bool,
    /// `source instanceof LivingEntity` — the catalyst's `ENTITY_DIE` gate
    /// (`SculkCatalystBlockEntity`).
    pub living: bool,
    /// `Entity.getUUID()` of the source (`VibrationInfo.uuid`, `VibrationInfo`): a queued
    /// vibration persists the UUID, not the runtime id.
    pub uuid: Option<uuid::Uuid>,
    /// `Projectile.getOwner()` of a projectile source (`VibrationInfo.getProjectileOwner`,
    /// `VibrationInfo`), captured at post time: its runtime id and UUID.
    pub projectile_owner: Option<EntityId>,
    /// The owner's UUID (`VibrationInfo.projectileOwnerUuid`, `VibrationInfo`).
    pub projectile_owner_uuid: Option<uuid::Uuid>,
}

/// `PositionSource` (`PositionSource`) — the port's listeners
/// are block-entity or warden backed: `BlockPositionSource`
/// (`BlockPositionSource`) and the warden's `EntityPositionSource`
/// (`EntityPositionSource`, see [`PositionSource::Entity`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PositionSource {
    /// `BlockPositionSource(BlockPos)`.
    Block(BlockPos),
    /// `EntityPositionSource(entity, yOffset)` — `entity.position().add(0, yOffset, 0)`.
    /// The entity's state lives on the host, so `pos` is the entity's position
    /// as of its last listener sync (`warden::sync_vibration_listener`, run at the
    /// warden's tick and after its travel).
    Entity { pos: Vec3 },
}

impl PositionSource {
    /// `BlockPositionSource.getPosition` (`BlockPositionSource`)
    /// — `Vec3.atCenterOf(pos)`, constant (no level lookup).
    #[inline]
    pub fn position(self) -> Vec3 {
        match self {
            PositionSource::Block(pos) => {
                Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
            }
            PositionSource::Entity { pos } => pos,
        }
    }
}

/// `GameEventListener.DeliveryMode` (`GameEventListener`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeliveryMode {
    /// `UNSPECIFIED` — delivered inline while the registries are visited
    /// (`GameEventDispatcher`).
    #[default]
    Unspecified,
    /// `BY_DISTANCE` — queued and delivered sorted by recipient distance
    /// (`GameEventDispatcher`).
    ByDistance,
}

/// The listener owner's delivery target (vanilla's `GameEventListener
/// .handleGameEvent` is a virtual call on the listener object; the port's
/// listeners are vibration systems living at a block position).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListenerTarget {
    /// `VibrationSystem.Listener` backed by the block entity at `pos`
    /// (`SculkSensorBlockEntity` and subclasses).
    Vibration { pos: BlockPos },
    /// `VibrationSystem.Listener` owned by a warden entity (`Warden.VibrationUser`,
    /// `Warden`). `block` is the entity's block position at its last
    /// sync: the registry section (`Entity.updateDynamicGameEventListener`).
    Entity { eid: EntityId, block: BlockPos },
}

impl ListenerTarget {
    /// The owner position — vanilla registers under the block entity's
    /// `getBlockPos().getY()` section (`LevelChunk`).
    #[inline]
    pub fn owner_pos(self) -> BlockPos {
        match self {
            ListenerTarget::Vibration { pos } => pos,
            ListenerTarget::Entity { block, .. } => block,
        }
    }
}

/// `CalibratedSculkSensorBlockEntity.VibrationUser.getBackSignal` samples,
/// taken once per post for the calibrated sensors in range. Keyed by the
/// sensor cell; the value is the post-time decision vanilla uses.
pub type BackSignals = rustc_hash::FxHashMap<BlockPos, i32>;

/// `GameEventListener.handleGameEvent(ServerLevel, Holder<GameEvent>,
/// Context, Vec3)` (`GameEventListener`) as a plain function:
/// the listener state lives on [`World`] (the BE lists), keyed by the
/// listener's [`ListenerTarget`].
pub type HandleGameEvent = fn(
    &mut World,
    &Listener,
    GameEvent,
    &GameEventCtx,
    Vec3,
    Option<SourceFlags>,
    i64,
    &BackSignals,
) -> bool;

/// `GameEventListener` (`GameEventListener`) — pure geometry
/// plus the delivery callback.
#[derive(Clone, Copy, Debug)]
pub struct Listener {
    /// `getListenerSource`.
    pub source: PositionSource,
    /// `getListenerRadius`.
    pub radius: i32,
    /// `getDeliveryMode`.
    pub delivery: DeliveryMode,
    /// The owning listener state (`VibrationSystem.Listener` at a block BE).
    pub target: ListenerTarget,
    /// `handleGameEvent`.
    pub handle: HandleGameEvent,
}

impl Listener {
    /// The owner's chunk-section key (`LevelChunk.getListenerRegistry`,
    /// `LevelChunk` — the registry is per section Y).
    pub fn section_key(self) -> (ChunkPos, i32) {
        let pos = self.target.owner_pos();
        (ChunkPos::new(pos.x >> 4, pos.z >> 4), pos.y >> 4)
    }
}

/// `EuclideanGameEventListenerRegistry` (`EuclideanGameEventListenerRegistry
///  Java`) for one chunk section.
///
/// The Java registry carries `processing` + pending add/remove lists
///  because `handleGameEvent` can run arbitrary block
/// code (the sculk catalyst's inline listener) that registers/unregisters
/// listeners mid-visit. The port reaches the same outcome from the dispatch
/// side: [`post`] snapshots the in-range listeners before delivering, so a
/// registration lands in this list and is not visited until the next post,
/// and [`SectionListeners::contains`] lets the delivery loop skip a listener
/// an earlier delivery unregistered. A nested post therefore sees the live
/// list rather than an empty one.
#[derive(Clone, Debug, Default)]
pub struct SectionListeners {
    /// `EuclideanGameEventListenerRegistry.listeners`.
    listeners: Vec<Listener>,
}

impl SectionListeners {
    /// `isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.listeners.is_empty()
    }

    /// `register` — appended like `Lists.newArrayList()`.
    pub fn register(&mut self, listener: Listener) {
        self.listeners.push(listener);
    }

    /// The warden's in-place refresh: `DynamicGameEventListener.move` leaves the
    /// registry slot alone while the section is unchanged. `false` when the
    /// section does not hold the entity's listener.
    pub(crate) fn replace_entity(&mut self, eid: EntityId, listener: Listener) -> bool {
        match self
            .listeners
            .iter_mut()
            .find(|l| matches!(l.target, ListenerTarget::Entity { eid: e, .. } if e == eid))
        {
            Some(slot) => {
                *slot = listener;
                true
            }
            None => false,
        }
    }

    /// `unregister` — identity removal
    /// (`Lists.newArrayList().remove`).
    pub fn unregister(&mut self, listener: &Listener) {
        if let Some(i) = self.listeners.iter().position(|l| same_listener(l, listener)) {
            self.listeners.swap_remove(i);
        }
    }

    /// `visitInRangeListeners`'s `listenersToRemove.remove(listener)` check
    /// : the dispatch snapshot skips a listener that a previous
    /// delivery of the same pass unregistered.
    pub fn contains(&self, listener: &Listener) -> bool {
        self.listeners.iter().any(|l| same_listener(l, listener))
    }

    /// `visitInRangeListeners` — skips listeners whose source
    /// position is not resolvable or lies outside `radius` of the source
    /// (`getPostableListenerPosition`), and reports `true`
    /// when anything was visited (`applicable`).
    pub fn visit_in_range(
        &self,
        source_position: Vec3,
        mut visit: impl FnMut(&Listener, Vec3),
    ) -> bool {
        let mut applicable = false;
        for listener in &self.listeners {
            if let Some(pos) = postable_listener_position(source_position, listener) {
                visit(listener, pos);
                applicable = true;
            }
        }
        applicable
    }
}

/// Listener identity — vanilla's `Set<GameEventListener>`/`List.remove`
/// use object identity; the port compares the geometry + target (the
/// `handle` fn pointer is part of the target's construction site).
fn same_listener(a: &Listener, b: &Listener) -> bool {
    a.source == b.source && a.radius == b.radius && a.target == b.target
}

/// `EuclideanGameEventListenerRegistry.getPostableListenerPosition`
/// : the listener position, or `None` when the (integer)
/// block distance to the source exceeds the listener radius.
fn postable_listener_position(source_position: Vec3, listener: &Listener) -> Option<Vec3> {
    let position = listener.source.position();
    let lp = BlockPos::new(
        position.x.floor() as i32,
        position.y.floor() as i32,
        position.z.floor() as i32,
    );
    let sp = BlockPos::new(
        source_position.x.floor() as i32,
        source_position.y.floor() as i32,
        source_position.z.floor() as i32,
    );
    let dist_sqr = (lp.x - sp.x) as i64 * (lp.x - sp.x) as i64
        + (lp.y - sp.y) as i64 * (lp.y - sp.y) as i64
        + (lp.z - sp.z) as i64 * (lp.z - sp.z) as i64;
    let radius_sqr = listener.radius as i64 * listener.radius as i64;
    if dist_sqr > radius_sqr {
        None
    } else {
        Some(position)
    }
}

/// One queued `BY_DISTANCE` delivery — `GameEvent.ListenerInfo`
/// (`GameEvent`), ordered by `distanceToRecipient`
/// (`source.distanceToSqr(recipientPos)`).
struct ListenerInfo {
    distance_to_recipient: f64,
    listener: Listener,
    source: Vec3,
}

/// `GameEventDispatcher`'s in-range snapshot (`visitInRangeListeners`,
/// `GameEventDispatcher`): the listeners of every resident section
/// within `radius`, with their postable position
/// (`getPostableListenerPosition`) already resolved.
pub(crate) fn listeners_in_range(
    world: &World,
    position: Vec3,
    radius: i32,
) -> Vec<(Listener, Vec3)> {
    let center = BlockPos::new(
        position.x.floor() as i32,
        position.y.floor() as i32,
        position.z.floor() as i32,
    );
    let section_min_x = (center.x - radius) >> 4;
    let section_min_y = (center.y - radius) >> 4;
    let section_min_z = (center.z - radius) >> 4;
    let section_max_x = (center.x + radius) >> 4;
    let section_max_y = (center.y + radius) >> 4;
    let section_max_z = (center.z + radius) >> 4;

    let mut visited: Vec<(Listener, Vec3)> = Vec::new();
    for chunk_x in section_min_x..=section_max_x {
        for chunk_z in section_min_z..=section_max_z {
            let cp = ChunkPos::new(chunk_x, chunk_z);
            // `getChunkNow` (`GameEventDispatcher`) — resident
            // chunks only; a cold chunk has no listeners to visit.
            if !world.chunks.contains_key(&cp) {
                continue;
            }
            for section_y in section_min_y..=section_max_y {
                let Some(section) = world.game_event_listeners.get(&(cp, section_y)) else {
                    continue;
                };
                section.visit_in_range(position, |listener, listener_pos| {
                    visited.push((*listener, listener_pos));
                });
            }
        }
    }
    visited
}

/// `ServerLevel.gameEvent` (`ServerLevel`) →
/// `GameEventDispatcher.post` (`GameEventDispatcher`).
///
/// `source` carries the source-entity flags resolved by the host
/// (`LevelAccess::game_event_source`) — `VibrationSystem.User
/// .isValidVibration` reads them at delivery. `back_signals` is the
/// post-time calibrated-sensor sample (vanilla's
/// `VibrationUser.canReceiveVibration` reads the back input only here).
///
/// The registries stay on [`World`] for the whole pass (vanilla's live on the
/// chunks): the visit collects the in-range listeners into a small local
/// snapshot first, then delivers. That keeps a nested post — an event emitted
/// from inside a listener (`SculkShriekerBlockEntity.tryRespond`'s `SHRIEK`,
/// a container event raised while a vibration is being scheduled) — able to
/// see the same registries, which vanilla allows and the previous
/// `mem::take` of the map did not. Registration during the pass lands in the
/// map and is not visited until the next post, and a listener unregistered
/// by an earlier delivery is skipped here, exactly like the deferred
/// `listenersToAdd`/`listenersToRemove` lists.
pub fn post(
    world: &mut World,
    game_time: i64,
    event: GameEvent,
    position: Vec3,
    ctx: &GameEventCtx,
    source: Option<SourceFlags>,
    back_signals: &BackSignals,
) {
    let visited = listeners_in_range(world, position, event.notification_radius());
    post_with_listeners(world, game_time, event, position, ctx, source, back_signals, visited);
}

/// [`post`] over a snapshot the caller already took, so the host can sample
/// the calibrated-sensor back inputs from the same listener set the delivery
/// walks (one section scan per event).
pub(crate) fn post_with_listeners(
    world: &mut World,
    game_time: i64,
    event: GameEvent,
    position: Vec3,
    ctx: &GameEventCtx,
    source: Option<SourceFlags>,
    back_signals: &BackSignals,
    visited: Vec<(Listener, Vec3)>,
) {
    let mut to_handle_by_distance: Vec<ListenerInfo> = Vec::new();
    for (listener, listener_pos) in visited {
        // `listenersToRemove.remove(listener)`: a listener an
        // earlier delivery of this pass unregistered is not visited.
        if !listener_registered(world, &listener) {
            continue;
        }
        match listener.delivery {
            DeliveryMode::ByDistance => to_handle_by_distance.push(ListenerInfo {
                distance_to_recipient: distance_sqr(position, listener_pos),
                listener,
                source: position,
            }),
            // `GameEventDispatcher` — inline for `UNSPECIFIED`
            // listeners.
            DeliveryMode::Unspecified => {
                (listener.handle)(world, &listener, event, ctx, position, source, game_time, back_signals);
            }
        }
    }

    if !to_handle_by_distance.is_empty() {
        handle_game_event_messages_in_queue(
            world,
            game_time,
            event,
            ctx,
            source,
            back_signals,
            &mut to_handle_by_distance,
        );
    }
}

/// Whether `listener` is still registered in its section
/// (`EuclideanGameEventListenerRegistry.listeners`).
fn listener_registered(world: &World, listener: &Listener) -> bool {
    world
        .game_event_listeners
        .get(&listener.section_key())
        .is_some_and(|section| section.contains(listener))
}

/// `GameEventDispatcher.handleGameEventMessagesInQueue`
/// (`GameEventDispatcher`) — `Collections.sort` orders the
/// `ListenerInfo`s by `distanceToRecipient` (`GameEvent`) and
/// delivers in that order.
fn handle_game_event_messages_in_queue(
    world: &mut World,
    game_time: i64,
    event: GameEvent,
    ctx: &GameEventCtx,
    source: Option<SourceFlags>,
    back_signals: &BackSignals,
    listener_infos: &mut [ListenerInfo],
) {
    listener_infos.sort_by(|a, b| a.distance_to_recipient.total_cmp(&b.distance_to_recipient));
    for info in listener_infos.iter() {
        (info.listener.handle)(world, &info.listener, event, ctx, info.source, source, game_time, back_signals);
    }
}

/// `Vec3.distanceToSqr(Vec3)`.
#[inline]
fn distance_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `Entity.gameEvent(event)` (`Entity`) — the source entity
/// is the emitter.
#[inline]
pub fn entity_ctx(entity: EntityId) -> GameEventCtx {
    GameEventCtx::of_source(Some(entity))
}

/// `Vec3.atCenterOf(BlockPos)` — the `LevelAccessor.gameEvent(..., BlockPos,
/// Context)` overload posts at the cell centre (`LevelAccessor`).
#[inline]
pub fn center_of(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `Entity.moveDist`/`nextStep` (`Entity`) — the step-effect
/// cadence state one entity carries. (`flyDist` only feeds flight-distance
/// stats and is not modelled.)
#[derive(Clone, Copy, Debug)]
pub struct StepTracker {
    /// `Entity.moveDist`.
    move_dist: f32,
    /// `Entity.nextStep` (`= 1.0F` initially).
    next_step: f32,
    /// Previous-tick `Entity.isInWater` — the `doWaterSplashEffect`
    /// transition gate (`Entity`).
    was_in_water: bool,
}

impl Default for StepTracker {
    fn default() -> Self {
        Self { move_dist: 0.0, next_step: 1.0, was_in_water: false }
    }
}

/// The entity-side gates of `Entity.vibrationAndSoundEffectsFromBlock`
/// (`Entity`) and the movement-emission tail
/// .
#[derive(Clone, Copy, Debug, Default)]
pub struct StepFlags {
    /// `MovementEmission.emitsSounds()` (`Entity`): `ALL` emits the step sound, `EVENTS` (squid, bat, breeze,
    /// endermite, silverfish, guardian, minecart, boat) does not.
    pub emits_sounds: bool,
    /// `Entity.onGround()`.
    pub on_ground: bool,
    /// `Entity.isCrouching()` — players only (`isShiftKeyDown`).
    pub crouching: bool,
    /// `Entity.isSwimming()`.
    pub swimming: bool,
    /// `Entity.isInWater()` — the SWIM arm and the splash
    /// transition.
    pub in_water: bool,
    /// `Entity.isFlapping()` (overridden by Bat/Allay/Bee/
    /// Chicken/Parrot/EnderDragon/Phantom/Vex) — the FLAP arm
    /// (`processFlappingMovement`).
    pub flapping: bool,
}

/// `Entity.applyMovementEmissionAndPlaySound` (`Entity`) over
/// one move — the vibration half of the movement-emission tail:
/// `moveDist` accumulates `0.6 ×` the clipped movement (the
/// full length while climbing, the horizontal otherwise) and past the
/// `nextStep` cadence `vibrationAndSoundEffectsFromBlock`
/// posts `GameEvent.STEP`, or — the `isInWater` else-arm —
/// `GameEvent.SWIM`; an air-supported move runs
/// `processFlappingMovement` (`GameEvent.FLAP`).
/// `doWaterSplashEffect`'s `GameEvent.SPLASH` (called from
/// `updateInWaterStateAndDoFluidPushing`) rides the water-entry
/// transition. The step *sound* half (`walkingStepSound`/`waterSwimSound`)
/// is not modelled. The port keys the effect off one cell —
/// `getOnPosLegacy()` (feet − 0.2) — where vanilla has the
/// `effectPos`/`supportingPos` pair (`getOnPos(0.2F)` vs `getOnPos()`,
/// which differ only on fences/walls/fence gates).
/// Deferred output of [`step_movement_deferred`]: which sounds and game events
/// this tick's movement triggered (all false on ~95% of ticks).
#[derive(Clone, Copy, Debug, Default)]
pub struct StepDeferred {
    pub sounds: StepSounds,
    pub splash: bool,
    pub flap: bool,
    pub step: bool,
    pub swim: bool,
}

impl StepDeferred {
    #[inline]
    pub fn any(&self) -> bool {
        self.sounds.walk
            || self.sounds.swim
            || self.sounds.splash
            || self.splash
            || self.flap
            || self.step
            || self.swim
    }
}

/// Pure, parallel-safe core of [`step_movement`]: advances `tracker` and
/// returns which sounds and `GameEvent`s need to be dispatched on the tick
/// thread.
pub fn step_movement_deferred(
    tracker: &mut StepTracker,
    clipped_movement: Vec3,
    effect: BlockState,
    flags: StepFlags,
) -> StepDeferred {
    let mut out = StepDeferred::default();
    let climbing = !effect.is_air()
        && (effect.is_in_tag("minecraft:climbable")
            || effect.block().name() == "minecraft:powder_snow");
    let moved_distance = (clipped_movement.x * clipped_movement.x
        + clipped_movement.y * clipped_movement.y
        + clipped_movement.z * clipped_movement.z)
        .sqrt()
        * 0.6000000238418579;
    let horizontal = (clipped_movement.x * clipped_movement.x
        + clipped_movement.z * clipped_movement.z)
        .sqrt()
        * 0.6000000238418579;
    tracker.move_dist += if climbing {
        moved_distance as f32
    } else {
        horizontal as f32
    };
    if flags.in_water && !tracker.was_in_water {
        out.splash = true;
        out.sounds.splash = true;
    }
    tracker.was_in_water = flags.in_water;
    if effect.is_air() {
        if flags.flapping {
            out.flap = true;
        }
        return out;
    }
    if tracker.move_dist <= tracker.next_step {
        return out;
    }
    let produced = (flags.on_ground
        || climbing
        || (flags.crouching && clipped_movement.y == 0.0))
        && !flags.swimming;
    if produced {
        out.step = true;
        tracker.next_step = (tracker.move_dist as i32) as f32 + 1.0;
        out.sounds.walk = flags.emits_sounds;
    } else if flags.in_water {
        tracker.next_step = (tracker.move_dist as i32) as f32 + 1.0;
        out.sounds.swim = flags.emits_sounds;
        out.swim = true;
    }
    out
}

pub fn step_movement<A: LevelAccess + ?Sized>(
    access: &mut A,
    tracker: &mut StepTracker,
    entity: EntityId,
    position: Vec3,
    clipped_movement: Vec3,
    effect: BlockState,
    flags: StepFlags,
) -> StepSounds {
    let out = step_movement_deferred(tracker, clipped_movement, effect, flags);
    if out.splash {
        access.game_event(
            GameEvent::SPLASH,
            position,
            GameEventCtx::of_source(Some(entity)),
        );
    }
    if out.flap {
        access.game_event(
            GameEvent::FLAP,
            position,
            GameEventCtx::of_source(Some(entity)),
        );
    }
    if out.step {
        access.game_event(
            GameEvent::STEP,
            position,
            GameEventCtx::of(Some(entity), Some(effect)),
        );
    }
    if out.swim {
        access.game_event(
            GameEvent::SWIM,
            position,
            GameEventCtx::of_source(Some(entity)),
        );
    }
    out.sounds
}

/// The sounds one movement tick plays: the walking step (`walkingStepSound`, `Entity`), the swim sound
/// (`waterSwimSound`, `Entity`) and the splash on entering water (`doWaterSplashEffect`, `Entity`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepSounds {
    pub walk: bool,
    pub swim: bool,
    pub splash: bool,
}

impl World {
    /// `LevelChunk.addGameEventListener` (`LevelChunk`):
    /// `getListenerRegistry(SectionPos.blockToSectionCoord(pos.getY()))
    /// .register(listener)` — the registry is created on first use
    /// (`LevelChunk`).
    pub fn register_game_event_listener(&mut self, listener: Listener) {
        let key = listener.section_key();
        self.game_event_listeners.entry(key).or_default().register(listener);
    }

    /// `LevelChunk.removeGameEventListener` (`LevelChunk`):
    /// unregister from the section registry and drop the registry when it
    /// empties (`removeGameEventListenerRegistry`).
    pub fn unregister_game_event_listener(&mut self, listener: &Listener) {
        let key = listener.section_key();
        let empty = if let Some(section) = self.game_event_listeners.get_mut(&key) {
            section.unregister(listener);
            section.is_empty()
        } else {
            false
        };
        if empty {
            self.game_event_listeners.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GameEvent` — the three constructor radii.
    #[test]
    fn notification_radius_table() {
        assert_eq!(GameEvent::STEP.notification_radius(), 16);
        assert_eq!(GameEvent::JUKEBOX_PLAY.notification_radius(), 10);
        assert_eq!(GameEvent::JUKEBOX_STOP_PLAY.notification_radius(), 10);
        assert_eq!(GameEvent::SHRIEK.notification_radius(), 32);
    }

    /// The 26.2 `minecraft:game_event` registry round-trips through the
    /// data tables (`registries.json`).
    #[test]
    fn registry_ids() {
        assert_eq!(GameEvent::STEP.protocol_id(), 42);
        assert_eq!(GameEvent::SCULK_SENSOR_TENDRILS_CLICKING.protocol_id(), 38);
        assert_eq!(GameEvent::RESONATE_15.protocol_id(), 60);
    }

    /// `GameEventTags.VIBRATIONS` membership (`tags.json`) — STEP is a
    /// vibration, `SHRIEK` is not.
    #[test]
    fn game_event_tags() {
        assert!(GameEvent::STEP.is("minecraft:vibrations"));
        assert!(!GameEvent::SHRIEK.is("minecraft:vibrations"));
        assert!(GameEvent::STEP.is("minecraft:ignore_vibrations_sneaking"));
    }

    /// `getPostableListenerPosition` (`EuclideanGameEventListenerRegistry
    ///  Java`) — the block-quantised radius test.
    #[test]
    fn postable_position_radius() {
        let listener = Listener {
            source: PositionSource::Block(BlockPos::new(0, 0, 0)),
            radius: 8,
            delivery: DeliveryMode::ByDistance,
            target: ListenerTarget::Vibration { pos: BlockPos::new(0, 0, 0) },
            handle: |_, _, _, _, _, _, _, _| false,
        };
        assert!(postable_listener_position(Vec3::new(7.5, 0.5, 0.0), &listener).is_some());
        // 8.5 floors to block 8 — `8² = 64`, not `> radius²` → in range
        // (`EuclideanGameEventListenerRegistry`).
        assert!(postable_listener_position(Vec3::new(8.5, 0.5, 0.0), &listener).is_some());
        assert!(postable_listener_position(Vec3::new(9.5, 0.5, 0.0), &listener).is_none());
        assert!(postable_listener_position(Vec3::new(0.5, 9.5, 0.5), &listener).is_none());
    }

    /// `Collections.sort` on `ListenerInfo` is a stable ascending
    /// `Double.compare(distanceToRecipient)` (`GameEvent`).
    #[test]
    fn queue_sorts_by_distance() {
        let mk = |z: f64| ListenerInfo {
            distance_to_recipient: z,
            listener: Listener {
                source: PositionSource::Block(BlockPos::new(0, 0, 0)),
                radius: 8,
                delivery: DeliveryMode::ByDistance,
                target: ListenerTarget::Vibration { pos: BlockPos::new(0, 0, z as i32) },
                handle: |_, _, _, _, _, _, _, _| false,
            },
            source: Vec3::ZERO,
        };
        let mut q = vec![mk(9.0), mk(1.0), mk(4.0), mk(1.0)];
        q.sort_by(|a, b| a.distance_to_recipient.total_cmp(&b.distance_to_recipient));
        let got: Vec<f64> = q.iter().map(|i| i.distance_to_recipient).collect();
        assert_eq!(got, vec![1.0, 1.0, 4.0, 9.0]);
    }
}
