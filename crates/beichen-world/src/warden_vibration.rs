//! Warden vibration listener — `Warden.VibrationUser` (`Warden`)
//! over the `VibrationSystem` port ([`crate::vibration`]).
//!
//! The listener belongs to the warden entity: `EntityPositionSource(warden,
//! warden.getEyeHeight())` (`Warden`, `EntityPositionSource`).
//! It hears at the warden's eye and sits in the registry section of the warden's
//! block position (`Entity.updateDynamicGameEventListener`).
//!
//! The work splits across the two crates. [`handle_listener`] runs at post time
//! and holds `VibrationSystem.Listener.handleGameEvent`'s validity gate
//! (`VibrationSystem`); accepted events wait in
//! [`World::warden_vibrations`]. The host's warden tick (`warden::pre_tick`) then
//! runs `canReceiveVibration` against the warden's live state, occlusion,
//! scheduling and `VibrationSystem.Ticker.tick`, and applies the
//! `onReceiveVibration` calls from [`World::warden_receives`]. The entity store
//! is not reachable from this crate, so the warden's own state stays on the host.

use mc_data::math::{BlockPos, Vec3};

use crate::access::LevelAccess;
use crate::game_event::{
    DeliveryMode, GameEvent, GameEventCtx, Listener, ListenerTarget, PositionSource, SourceFlags,
};
use crate::state::World;
use crate::update::EntityId;
use crate::vibration::User;

/// `Warden.VibrationUser.GAME_EVENT_LISTENER_RANGE` (`Warden`).
pub const LISTENER_RADIUS: i32 = 16;

/// A game event a warden listener accepted at post time, awaiting the warden's
/// delivery pass. `source_pos` and `game_time` are the post-time values, so the
/// arrival time matches an inline delivery.
#[derive(Clone, Copy, Debug)]
pub struct PendingWardenVibration {
    pub eid: EntityId,
    pub event: GameEvent,
    pub ctx: GameEventCtx,
    pub source_pos: Vec3,
    pub source: Option<SourceFlags>,
    pub game_time: i64,
}

/// The `onReceiveVibration` arguments (`Warden`) raised by
/// `vibration::tick` and applied by the host.
#[derive(Clone, Copy, Debug)]
pub struct WardenReceive {
    pub eid: EntityId,
    pub pos: BlockPos,
    pub source_entity: Option<EntityId>,
    pub projectile_owner: Option<EntityId>,
    pub receiving_distance: f32,
}

/// The warden's `VibrationSystem.User` for one delivery or tick. `can_receive`
/// is the host's `canReceiveVibration` (`Warden`), evaluated for the
/// candidate's source block and source entity.
#[derive(Clone, Copy, Debug)]
pub struct WardenUser {
    pub eid: EntityId,
    pub position: Vec3,
    pub can_receive: bool,
}

impl User for WardenUser {
    fn listener_radius(&self) -> i32 {
        LISTENER_RADIUS
    }

    fn position_source(&self) -> PositionSource {
        PositionSource::Entity { pos: self.position }
    }

    fn can_receive_vibration(
        &self,
        _world: &World,
        _pos: BlockPos,
        _event: GameEvent,
        _ctx: &GameEventCtx,
    ) -> bool {
        self.can_receive
    }

    /// `GameEventTags.WARDEN_CAN_LISTEN` (`Warden`).
    fn listenable_events(&self) -> &'static str {
        "minecraft:warden_can_listen"
    }

    /// `Warden.VibrationUser.canTriggerAvoidVibration` (`Warden`).
    fn can_trigger_avoid_vibration(&self) -> bool {
        true
    }

    /// `Warden.VibrationUser.onReceiveVibration` (`Warden`): queued;
    /// the host applies the warden's half.
    fn on_receive_vibration<A: LevelAccess>(
        &self,
        access: &mut A,
        pos: BlockPos,
        _event: GameEvent,
        source_entity: Option<EntityId>,
        projectile_owner: Option<EntityId>,
        receiving_distance: f32,
    ) {
        access.world_mut().warden_receives.push(WardenReceive {
            eid: self.eid,
            pos,
            source_entity,
            projectile_owner,
            receiving_distance,
        });
    }
}

/// The warden's listener: `new VibrationSystem.Listener(warden)` over
/// `EntityPositionSource(warden, eyeHeight)`. `block` is the warden's block
/// position (the section), `eye` its listening position.
pub fn listener(eid: EntityId, block: BlockPos, eye: Vec3) -> Listener {
    Listener {
        source: PositionSource::Entity { pos: eye },
        radius: LISTENER_RADIUS,
        delivery: DeliveryMode::Unspecified,
        target: ListenerTarget::Entity { eid, block },
        handle: handle_listener,
    }
}

/// `VibrationSystem.Listener.handleGameEvent` (`VibrationSystem`),
/// the post-time half: the validity gate (`isValidVibration`). Accepted events
/// are queued for the warden's delivery pass.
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
    let ListenerTarget::Entity { eid, .. } = listener.target else {
        return false;
    };
    let user = WardenUser { eid, position: listener.source.position(), can_receive: false };
    if !user.is_valid_vibration(world, event, ctx, source) {
        return false;
    }
    world.warden_vibrations.push(PendingWardenVibration {
        eid,
        event,
        ctx: *ctx,
        source_pos,
        source,
        game_time,
    });
    true
}

impl World {
    /// `Warden.updateDynamicGameEventListener` → `DynamicGameEventListener`
    /// add/move: registers the warden's listener, refreshes it in place while its
    /// section is unchanged, and moves it when the section changes.
    pub fn sync_entity_game_event_listener(&mut self, eid: EntityId, listener: Listener) {
        match self.entity_game_event_listeners.get(&eid).copied() {
            None => self.register_game_event_listener(listener),
            Some(old) if old.section_key() == listener.section_key() => {
                let key = listener.section_key();
                let replaced = self
                    .game_event_listeners
                    .get_mut(&key)
                    .is_some_and(|section| section.replace_entity(eid, listener));
                if !replaced {
                    self.register_game_event_listener(listener);
                }
            }
            Some(old) => {
                self.unregister_game_event_listener(&old);
                self.register_game_event_listener(listener);
            }
        }
        self.entity_game_event_listeners.insert(eid, listener);
    }

    /// `DynamicGameEventListener.remove` for a warden that left the level.
    pub fn remove_entity_game_event_listener(&mut self, eid: EntityId) {
        if let Some(old) = self.entity_game_event_listeners.remove(&eid) {
            self.unregister_game_event_listener(&old);
        }
    }

    /// Drains the queued candidates of warden `eid`, in post order.
    pub fn take_warden_vibrations(&mut self, eid: EntityId) -> Vec<PendingWardenVibration> {
        let mut out = Vec::new();
        self.warden_vibrations.retain(|p| {
            if p.eid == eid {
                out.push(*p);
                false
            } else {
                true
            }
        });
        out
    }

    /// Drains the `onReceiveVibration` calls raised for warden `eid`.
    pub fn take_warden_receives(&mut self, eid: EntityId) -> Vec<WardenReceive> {
        let mut out = Vec::new();
        self.warden_receives.retain(|r| {
            if r.eid == eid {
                out.push(*r);
                false
            } else {
                true
            }
        });
        out
    }
}
