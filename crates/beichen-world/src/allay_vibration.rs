//! Allay vibration listener — `Allay.VibrationUser` (`Allay`) over the
//! `VibrationSystem` port ([`crate::vibration`]).
//!
//! Same split as the warden's listener ([`crate::warden_vibration`]): the listener
//! belongs to the allay entity (`EntityPositionSource(allay, getEyeHeight())`,
//! `Allay`), sits in the registry section of the allay's block
//! position, and hears `#minecraft:allay_can_listen` events within 16 blocks
//! (`VIBRATION_EVENT_LISTENER_RANGE`, `Allay`). `handle_listener` runs at
//! post time (`isValidVibration`, `VibrationSystem`) and queues the
//! accepted event; the allay's tick runs `canReceiveVibration` against its live
//! memories, `VibrationSystem.Ticker.tick`, and applies `onReceiveVibration`
//! ([`crate::allay_vibration::AllayReceive`]) through `AllayAi.hearNoteblock`.
//!
//! Unlike the warden, `Allay.VibrationUser.canTriggerAvoidVibration` is the default
//! `false` (no `Allay` override), so the sneak branch never queues an avoid source.

use mc_data::math::{BlockPos, Vec3};

use crate::access::LevelAccess;
use crate::game_event::{
    DeliveryMode, GameEvent, GameEventCtx, Listener, ListenerTarget, PositionSource, SourceFlags,
};
use crate::state::World;
use crate::update::EntityId;
use crate::vibration::User;

/// `Allay.VibrationUser.VIBRATION_EVENT_LISTENER_RANGE` (`Allay`).
pub const LISTENER_RADIUS: i32 = 16;

/// A game event an allay listener accepted at post time, awaiting the allay's
/// delivery pass. Same fields as [`crate::warden_vibration::PendingWardenVibration`].
#[derive(Clone, Copy, Debug)]
pub struct PendingAllayVibration {
    pub eid: EntityId,
    pub event: GameEvent,
    pub ctx: GameEventCtx,
    pub source_pos: Vec3,
    pub source: Option<SourceFlags>,
    pub game_time: i64,
}

/// The `onReceiveVibration` arguments (`Allay`) raised by
/// `vibration::tick` and applied by the host.
#[derive(Clone, Copy, Debug)]
pub struct AllayReceive {
    pub eid: EntityId,
    pub pos: BlockPos,
    pub event: GameEvent,
    pub source_entity: Option<EntityId>,
    pub projectile_owner: Option<EntityId>,
    pub receiving_distance: f32,
}

/// The allay's `VibrationSystem.User` for one delivery or tick. `can_receive` is the
/// host's `canReceiveVibration` (`Allay`), evaluated for the candidate's
/// source block.
#[derive(Clone, Copy, Debug)]
pub struct AllayUser {
    pub eid: EntityId,
    pub position: Vec3,
    pub can_receive: bool,
}

impl User for AllayUser {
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

    /// `GameEventTags.ALLAY_CAN_LISTEN` (`Allay`).
    fn listenable_events(&self) -> &'static str {
        "minecraft:allay_can_listen"
    }

    /// `Allay.onReceiveVibration` (`Allay`): queued; the host applies the
    /// allay's half (`AllayAi.hearNoteblock` for `NOTE_BLOCK_PLAY`).
    fn on_receive_vibration<A: LevelAccess>(
        &self,
        access: &mut A,
        pos: BlockPos,
        event: GameEvent,
        source_entity: Option<EntityId>,
        projectile_owner: Option<EntityId>,
        receiving_distance: f32,
    ) {
        access.world_mut().allay_receives.push(AllayReceive {
            eid: self.eid,
            pos,
            event,
            source_entity,
            projectile_owner,
            receiving_distance,
        });
    }
}

/// The allay's listener: `new VibrationSystem.Listener(allay)` over
/// `EntityPositionSource(allay, eyeHeight)`. `block` is the allay's block position
/// (the section), `eye` its listening position.
pub fn listener(eid: EntityId, block: BlockPos, eye: Vec3) -> Listener {
    Listener {
        source: PositionSource::Entity { pos: eye },
        radius: LISTENER_RADIUS,
        delivery: DeliveryMode::Unspecified,
        target: ListenerTarget::Entity { eid, block },
        handle: handle_listener,
    }
}

/// `VibrationSystem.Listener.handleGameEvent` (`VibrationSystem`), the
/// post-time half: the validity gate. Accepted events are queued for the allay.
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
    let user = AllayUser { eid, position: listener.source.position(), can_receive: false };
    if !user.is_valid_vibration(world, event, ctx, source) {
        return false;
    }
    world.allay_vibrations.push(PendingAllayVibration {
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
    /// Drains the queued candidates of allay `eid`, in post order.
    pub fn take_allay_vibrations(&mut self, eid: EntityId) -> Vec<PendingAllayVibration> {
        let mut out = Vec::new();
        self.allay_vibrations.retain(|p| {
            if p.eid == eid {
                out.push(*p);
                false
            } else {
                true
            }
        });
        out
    }

    /// Drains the `onReceiveVibration` calls raised for allay `eid`.
    pub fn take_allay_receives(&mut self, eid: EntityId) -> Vec<AllayReceive> {
        let mut out = Vec::new();
        self.allay_receives.retain(|r| {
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
