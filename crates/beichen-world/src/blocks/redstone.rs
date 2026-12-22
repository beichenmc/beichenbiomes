//! Redstone signal reads (26.3 `SignalGetter` defaults plus the per-block
//! `getSignal` / `getDirectSignal` / `ownSignal` overrides they consume), and
//! the `neighborChanged` arms that only read a signal (note block, dispenser,
//! door, trapdoor, fence gate).
//!
//! The redstone wire is ported in `redstone_wire.rs` (block state) and
//! `redstone_wire_power.rs` (evaluator and neighbour hooks). The repeater and
//! the comparator are ported in `diode.rs` and `comparator.rs`, the observer in
//! `observer.rs`, and the torches in `torch.rs`. The tripwire hook's
//! `getDirectSignal` override is the `tripwire_hook` arm of `direct_of`. The
//! daylight detector's toggle and `updateSignalStrength` are
//! `daylight_use_without_item` and `daylight_update_signal_strength`; its block
//! entity list and ticker are in `daylight_detector.rs`.

use std::sync::LazyLock;

use super::connect::offset;
use super::redstone_wire;
use super::{dir, prop, set};
use crate::access::{LevelAccess, ShapeContext};
use crate::game_event::{GameEvent, GameEventCtx};
use crate::environment::day_float;
use crate::update::EntityId;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_nbt::Tag;
use mc_worldgen::mth;

/// Compact 3-byte per-`BlockState` redstone metadata LUT (~90 KiB across all
/// MC 26.4 states, L2-resident). Eliminates per-call block-name string matching
/// and `property().parse()` on every signal/wire query.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RedstoneMeta {
    pub kind: u8,
    /// Low 4 bits: `own_signal` (0..=15) or wire `power` (0..=15).
    /// High 4 bits: `facing` (0..=5, or 7 = None) / `connected_dir` for lever & button.
    pub own_and_dir: u8,
    /// For `RedstoneWire`: 2 bits per horizontal dir (N:0..2, E:2..4, S:4..6, W:6..8).
    /// For non-wire blocks: bit 0 = is_trapdoor, bit 1 = is_hopper.
    pub aux: u8,
}

pub(super) mod rkind {
    pub const PLAIN: u8 = 0;
    pub const REDSTONE_WIRE: u8 = 1;
    pub const STATIC_OWN: u8 = 2;
    pub const REDSTONE_TORCH: u8 = 3;
    pub const REDSTONE_WALL_TORCH: u8 = 4;
    pub const REPEATER: u8 = 5;
    pub const OBSERVER: u8 = 6;
    pub const COMPARATOR: u8 = 7;
    pub const SCULK_SENSOR: u8 = 8;
    pub const CALIBRATED_SCULK_SENSOR: u8 = 9;
    pub const TRAPPED_CHEST: u8 = 10;
    pub const JUKEBOX: u8 = 11;
    pub const LIGHTNING_ROD: u8 = 12;
    pub const LECTERN: u8 = 13;
    pub const DETECTOR_RAIL: u8 = 14;
    pub const LEVER_OR_BUTTON: u8 = 15;
    pub const PRESSURE_PLATE: u8 = 16;
    pub const TRIPWIRE_HOOK: u8 = 17;
}

const DIR_NONE: u8 = 7;

impl RedstoneMeta {
    const PLAIN: Self = Self { kind: rkind::PLAIN, own_and_dir: DIR_NONE << 4, aux: 0 };

    #[inline(always)]
    pub const fn own(self) -> i32 {
        (self.own_and_dir & 0x0F) as i32
    }

    #[inline(always)]
    pub const fn dir(self) -> Option<u8> {
        let d = self.own_and_dir >> 4;
        if d < 6 { Some(d) } else { None }
    }

    #[inline(always)]
    pub const fn is_signal_source(self) -> bool {
        self.kind >= rkind::STATIC_OWN
    }

    #[inline(always)]
    pub const fn is_wire(self) -> bool {
        self.kind == rkind::REDSTONE_WIRE
    }

    #[inline(always)]
    pub const fn is_trapdoor(self) -> bool {
        self.kind != rkind::REDSTONE_WIRE && (self.aux & 1) != 0
    }

    #[inline(always)]
    pub const fn is_hopper(self) -> bool {
        self.kind != rkind::REDSTONE_WIRE && (self.aux & 2) != 0
    }
}

fn compute_redstone_meta(state: BlockState) -> RedstoneMeta {
    let block = state.block();
    let name = block.name();
    let powered = prop(state, "powered") == Some("true");
    let on = |b: bool| -> u8 { if b { 15 } else { 0 } };
    let power_u8 = || -> u8 {
        prop(state, "power")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0)
            .min(15)
    };
    let face_dir = || -> u8 { prop(state, "facing").and_then(dir::from_name).unwrap_or(DIR_NONE) };

    if name == redstone_wire::NAME {
        let enc_side = |k: &str| -> u8 {
            match prop(state, k) {
                Some("side") => 1,
                Some("up") => 2,
                _ => 0,
            }
        };
        let packed = enc_side("north")
            | (enc_side("east") << 2)
            | (enc_side("south") << 4)
            | (enc_side("west") << 6);
        return RedstoneMeta {
            kind: rkind::REDSTONE_WIRE,
            own_and_dir: (DIR_NONE << 4) | power_u8(),
            aux: packed,
        };
    }

    let mut aux = 0u8;
    if name.ends_with("trapdoor") {
        aux |= 1;
    }
    if name == "minecraft:hopper" {
        aux |= 2;
    }

    let (kind, own, d) = if super::misc::is_pressure_plate(block) {
        let own = if name.ends_with("_weighted_pressure_plate") {
            power_u8()
        } else {
            on(powered)
        };
        (rkind::PRESSURE_PLATE, own, DIR_NONE)
    } else if name == "minecraft:lever" || name.ends_with("_button") {
        let cd = match prop(state, "face") {
            Some("ceiling") => dir::DOWN,
            Some("floor") => dir::UP,
            _ => prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH),
        };
        (rkind::LEVER_OR_BUTTON, on(powered), cd)
    } else if name.ends_with("lightning_rod") {
        (rkind::LIGHTNING_ROD, on(powered), face_dir())
    } else {
        match name {
            "minecraft:redstone_block" => (rkind::STATIC_OWN, 15, DIR_NONE),
            "minecraft:target" | "minecraft:daylight_detector" => (rkind::STATIC_OWN, power_u8(), DIR_NONE),
            "minecraft:redstone_torch" => (rkind::REDSTONE_TORCH, on(prop(state, "lit") == Some("true")), DIR_NONE),
            "minecraft:redstone_wall_torch" => (
                rkind::REDSTONE_WALL_TORCH,
                on(prop(state, "lit") == Some("true")),
                face_dir(),
            ),
            "minecraft:repeater" => (rkind::REPEATER, on(powered), face_dir()),
            "minecraft:observer" => (rkind::OBSERVER, on(powered), face_dir()),
            "minecraft:comparator" => (rkind::COMPARATOR, 0, face_dir()),
            "minecraft:sculk_sensor" => (rkind::SCULK_SENSOR, power_u8(), DIR_NONE),
            "minecraft:calibrated_sculk_sensor" => (rkind::CALIBRATED_SCULK_SENSOR, power_u8(), face_dir()),
            "minecraft:trapped_chest" => (rkind::TRAPPED_CHEST, 0, DIR_NONE),
            "minecraft:jukebox" => (rkind::JUKEBOX, 0, DIR_NONE),
            "minecraft:lectern" => (rkind::LECTERN, on(powered), DIR_NONE),
            "minecraft:detector_rail" => (rkind::DETECTOR_RAIL, on(powered), DIR_NONE),
            "minecraft:tripwire_hook" => (rkind::TRIPWIRE_HOOK, on(powered), face_dir()),
            _ => (rkind::PLAIN, 0, DIR_NONE),
        }
    };

    RedstoneMeta {
        kind,
        own_and_dir: (d << 4) | (own & 0x0F),
        aux,
    }
}

static REDSTONE_META: LazyLock<Box<[RedstoneMeta]>> = LazyLock::new(|| {
    let n = BlockState::count();
    let mut table = Vec::with_capacity(n);
    for id in 0..n {
        table.push(compute_redstone_meta(BlockState(id as u16)));
    }
    table.into_boxed_slice()
});

#[inline(always)]
pub(super) fn meta(state: BlockState) -> RedstoneMeta {
    REDSTONE_META.get(state.0 as usize).copied().unwrap_or(RedstoneMeta::PLAIN)
}

#[inline(always)]
pub(super) fn wire_block() -> Option<Block> {
    static WIRE_BLOCK: LazyLock<Option<Block>> = LazyLock::new(|| Block::from_name(redstone_wire::NAME));
    *WIRE_BLOCK
}

/// `SignalGetter.getDirectSignalTo` (SignalGetter-...): the strongest
/// direct source touching `pos`, scanned DOWN, UP, NORTH, SOUTH, WEST, EAST.
fn direct_signal_to(world: &impl ShapeContext, pos: BlockPos, should_signal: bool) -> i32 {
    let mut result = 0;
    for d in dir::ALL {
        result = result.max(direct_signal(world, offset(pos, d), d, should_signal));
        if result >= 15 {
            return result;
        }
    }
    result
}

/// `SignalGetter.getDirectSignal` (SignalGetter).
pub(super) fn direct_signal(world: &impl ShapeContext, pos: BlockPos, d: u8, should_signal: bool) -> i32 {
    direct_of(world, pos, world.get_block(pos), d, should_signal)
}

/// `SignalGetter.getSignal` (SignalGetter): a redstone conductor
/// (`isRedstoneConductor`, SignalGetter) also takes the strongest
/// direct source touching it.
pub fn signal(world: &impl ShapeContext, pos: BlockPos, d: u8) -> i32 {
    signal_at(world, pos, d, true)
}

/// `SignalGetter.getSignal` with the wire's `shouldSignal` threaded explicitly.
fn signal_at(world: &impl ShapeContext, pos: BlockPos, d: u8, should_signal: bool) -> i32 {
    let state = world.get_block(pos);
    let s = signal_of(world, pos, state, d, should_signal);
    if state.physics().is_redstone_conductor {
        s.max(direct_signal_to(world, pos, should_signal))
    } else {
        s
    }
}

/// `SignalGetter.getBestNeighborSignal` (SignalGetter). `should_signal`
/// false is `RedstoneWireBlock.getBlockSignal` (RedstoneWireBlock), which
/// `RedstoneWireEvaluator.getBlockSignal` (`RedstoneWireEvaluator`) delegates to.
pub(super) fn best_neighbor_signal(world: &impl ShapeContext, pos: BlockPos, should_signal: bool) -> i32 {
    let mut best = 0;
    for d in dir::ALL {
        let s = signal_at(world, offset(pos, d), d, should_signal);
        if s >= 15 {
            return 15;
        }
        best = best.max(s);
    }
    best
}

/// `SignalGetter.hasNeighborSignal` (SignalGetter).
pub fn has_neighbor_signal(world: &impl ShapeContext, pos: BlockPos) -> bool {
    dir::ALL.iter().any(|&d| signal(world, offset(pos, d), d) > 0)
}

/// `SignalGetter.getBestOwnOrNeighbourSignal` (SignalGetter): the
/// strongest of the neighbour signal and the block's own signal (only when the
/// block is a signal source, `Block.isSignalSource`).
pub fn best_own_or_neighbour_signal(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    let state = world.get_block(pos);
    let own = if super::redstone_wire::is_signal_source(state) { own_signal(state) } else { 0 };
    best_neighbor_signal(world, pos, true).max(own)
}

/// `BlockState.getSignal(level, pos, direction)`: the per-block override, or
/// the `BlockBehaviour.getSignal` default (`ownSignal`, BlockBehaviour).
#[inline(always)]
fn signal_of(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    let m = meta(state);
    match m.kind {
        rkind::PLAIN => 0,
        rkind::STATIC_OWN
        | rkind::SCULK_SENSOR
        | rkind::LIGHTNING_ROD
        | rkind::LECTERN
        | rkind::DETECTOR_RAIL
        | rkind::LEVER_OR_BUTTON
        | rkind::PRESSURE_PLATE
        | rkind::TRIPWIRE_HOOK => m.own(),
        rkind::REDSTONE_TORCH => if d != dir::UP { m.own() } else { 0 },
        rkind::REDSTONE_WALL_TORCH => if m.dir() != Some(d) { m.own() } else { 0 },
        rkind::REPEATER | rkind::OBSERVER => if m.dir() == Some(d) { m.own() } else { 0 },
        rkind::CALIBRATED_SCULK_SENSOR => if m.dir() == Some(d) { 0 } else { m.own() },
        rkind::REDSTONE_WIRE => redstone_wire::get_signal(world, pos, state, d, should_signal),
        rkind::COMPARATOR => {
            if m.dir() == Some(d) {
                super::comparator::own_signal(world, pos, state)
            } else {
                0
            }
        }
        rkind::TRAPPED_CHEST => world.chest_open_count(pos).clamp(0, 15),
        rkind::JUKEBOX => if world.jukebox_playing(pos) { 15 } else { 0 },
        _ => 0,
    }
}

/// `BlockState.getDirectSignal` overrides (26.3). Defaults to 0
/// (BlockBehaviour).
#[inline(always)]
fn direct_of(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    let m = meta(state);
    match m.kind {
        rkind::PLAIN | rkind::STATIC_OWN | rkind::JUKEBOX => 0,
        rkind::REDSTONE_WIRE => redstone_wire::get_signal(world, pos, state, d, should_signal),
        rkind::REDSTONE_TORCH | rkind::REDSTONE_WALL_TORCH => {
            if d == dir::DOWN { signal_of(world, pos, state, d, should_signal) } else { 0 }
        }
        rkind::REPEATER | rkind::OBSERVER => if m.dir() == Some(d) { m.own() } else { 0 },
        rkind::COMPARATOR => {
            if m.dir() == Some(d) {
                super::comparator::own_signal(world, pos, state)
            } else {
                0
            }
        }
        rkind::SCULK_SENSOR => if d == dir::UP { m.own() } else { 0 },
        rkind::CALIBRATED_SCULK_SENSOR => {
            if d == dir::UP && m.dir() != Some(dir::UP) { m.own() } else { 0 }
        }
        rkind::TRAPPED_CHEST => if d == dir::UP { world.chest_open_count(pos).clamp(0, 15) } else { 0 },
        rkind::LIGHTNING_ROD | rkind::TRIPWIRE_HOOK => {
            if m.own() > 0 && m.dir() == Some(d) { 15 } else { 0 }
        }
        rkind::LECTERN | rkind::DETECTOR_RAIL => if d == dir::UP && m.own() > 0 { 15 } else { 0 },
        rkind::LEVER_OR_BUTTON => if m.own() > 0 && m.dir() == Some(d) { 15 } else { 0 },
        rkind::PRESSURE_PLATE => if d == dir::UP { m.own() } else { 0 },
        _ => 0,
    }
}

/// `BlockBehaviour.ownSignal` overrides (26.3). Lever and button power comes from
/// `direct_of`; the comparator's output is `comparator::own_signal`.
#[inline]
pub fn own_signal(state: BlockState) -> i32 {
    meta(state).own()
}

/// `FaceAttachedHorizontalDirectionalBlock.getConnectedDirection` (lines 69-75).
fn connected_dir(state: BlockState) -> u8 {
    match prop(state, "face") {
        Some("ceiling") => dir::DOWN,
        Some("floor") => dir::UP,
        _ => facing(state).unwrap_or(dir::NORTH),
    }
}

fn facing(state: BlockState) -> Option<u8> {
    prop(state, "facing").and_then(dir::from_name)
}

/// `LeverBlock.pull` (`LeverBlock`) with a null player, as
/// `LeverBlock.useWithoutItem` calls it on the server (`LeverBlock`): `POWERED` cycles and the state is
/// written (`setBlockAndUpdate`, flags 3), `LeverBlock.updateNeighbours` (`LeverBlock`) notifies the
/// lever's cell and the cell it is attached to, `LeverBlock.playSound` (`LeverBlock`) plays the click to
/// every player (volume 0.3, pitch 0.6 on or 0.5 off), and the game event has no source entity.
pub fn lever_pull(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let powered = prop(state, "powered") != Some("true");
    let after = set(state, "powered", if powered { "true" } else { "false" });
    server.set_block(pos, after, 3);
    let front = dir::opposite(connected_dir(after));
    crate::neighbor::update_neighbors_at(server, pos, state.block());
    crate::neighbor::update_neighbors_at(server, offset(pos, front), state.block());
    server.broadcast_sound_at(pos, "minecraft:block.lever.click", 0.3, if powered { 0.6 } else { 0.5 });
    let event = if powered { GameEvent::BLOCK_ACTIVATE } else { GameEvent::BLOCK_DEACTIVATE };
    server.game_event_at(event, pos, GameEventCtx::of_source(None));
}

/// `RedStoneOreBlock` (`minecraft:redstone_ore`, `minecraft:deepslate_redstone_ore`).
pub fn is_redstone_ore(name: &str) -> bool {
    matches!(name, "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore")
}

/// `RedStoneOreBlock.interact` (`RedStoneOreBlock`): an unlit ore is
/// written lit (`setBlockAndUpdate`, flags 3). Its particles are client-side and not sent from here. Called from
/// the attack path (`RedStoneOreBlock.attack`), the item-use path (`useItemOn`) and the empty-hand
/// use, which is `useItemOn` with an empty stack.
pub fn ore_interact(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "lit") != Some("true") {
        server.set_block(pos, set(state, "lit", "true"), 3);
    }
}

/// `RedStoneOreBlock.randomTick` (`RedStoneOreBlock`): a lit ore is
/// written unlit (`setBlockAndUpdate`, flags 3).
pub fn ore_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "lit") == Some("true") {
        server.set_block(pos, set(state, "lit", "false"), 3);
    }
}

/// `DaylightDetectorBlock.useWithoutItem` (`DaylightDetectorBlock`) past its `mayBuild` gate, which the server
/// dispatch applies first (the gate's `super.useWithoutItem` is PASS). `INVERTED` cycles and the state is written with
/// flags 2, so no neighbour update runs. `BLOCK_CHANGE` is posted with the clicking player as the source and the
/// new state as the affected state, and the signal is recomputed from the new state.
pub fn daylight_use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, player: EntityId) {
    let next = set(state, "inverted", bool_str(prop(state, "inverted") != Some("true")));
    server.set_block(pos, next, 2);
    server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of(Some(player), Some(next)));
    daylight_update_signal_strength(server, pos, next);
}

/// `DaylightDetectorBlock.updateSignalStrength` (`DaylightDetectorBlock`). The brightness is
/// `Level.getEffectiveSkyBrightness` (`LevelReader`): the sky light at the cell minus the weather-aware sky
/// darken, floored at 0. An inverted detector reads `15 - brightness`. Otherwise the brightness is scaled by the
/// cosine of the sun angle (`EnvironmentAttributes.SUN_ANGLE`, degrees), with the angle pulled toward the nearer
/// horizon by 20%, and rounded. `POWER` is written with flags 3 only when it changes.
pub fn daylight_update_signal_strength(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let darken = server.sky_darken();
    let mut target = (server.sky_light_at(pos) - darken).max(0);
    let mut sun_angle = day_float("visual/sun_angle", server.day_time(), 0.0) * 0.017453292;
    if prop(state, "inverted") == Some("true") {
        target = 15 - target;
    } else if target > 0 {
        let offset = if sun_angle < 3.1415927 { 0.0 } else { 6.2831855 };
        sun_angle += (offset - sun_angle) * 0.2;
        target = (target as f32 * mth::cos(f64::from(sun_angle)) + 0.5).floor() as i32;
    }
    let target = target.clamp(0, 15);
    let power = prop(state, "power").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    if power != target {
        server.set_block(pos, set(state, "power", &target.to_string()), 3);
    }
}

/// `TargetBlock.onPlace` (`TargetBlock`): a target placed (block changed) with a
/// stored output and no queued reset tick drops its POWER at flags 18
/// (`UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`).
pub fn target_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let power = prop(state, "power").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    if power <= 0 || server.has_scheduled_block_tick(pos, state.block()) {
        return;
    }
    if let Some(cleared) = state.with_property("power", "0") {
        server.set_block(
            pos,
            cleared,
            crate::update::flags::UPDATE_CLIENTS | crate::update::flags::UPDATE_KNOWN_SHAPE,
        );
    }
}

/// `NoteBlock.neighborChanged` (NoteBlock).
/// `AbstractSkullBlock.neighborChanged` (AbstractSkullBlock): `POWERED` follows the signal at the skull, written
/// with flags 2. Covers the standing and wall heads and skulls (`SkullBlock`, `WallSkullBlock`).
pub fn skull_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal != (prop(state, "powered") == Some("true")) {
        server.set_block(pos, set(state, "powered", bool_str(signal)), 2);
    }
}

pub fn note_block_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    if signal {
        play_note(server, pos, state);
    }
    server.set_block(pos, set(state, "powered", if signal { "true" } else { "false" }), 3);
}

/// `NoteBlock.playNote` (NoteBlock): `blockEvent(pos, this, 0, 0)`
/// when the instrument works above the block or the cell above is air.
fn play_note(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let instrument = prop(state, "instrument").unwrap_or("harp");
    if crate::note_block::works_above_note_block(instrument)
        || server.get_block(offset(pos, dir::UP)).is_air()
    {
        server.queue_block_event(pos, 0, 0, state.block());
        // `level.gameEvent(source, NOTE_BLOCK_PLAY, pos)` (`NoteBlock`);
        // the neighbour path has no source entity.
        server.game_event_at(
            crate::game_event::GameEvent::NOTE_BLOCK_PLAY,
            pos,
            crate::game_event::GameEventCtx::of_source(None),
        );
    }
}

/// `DispenserBlock.neighborChanged` (DispenserBlock). The dropper
/// inherits it.
pub fn dispenser_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let should = has_neighbor_signal(&*server, pos) || has_neighbor_signal(&*server, offset(pos, dir::UP));
    let triggered = prop(state, "triggered") == Some("true");
    if should && !triggered {
        super::schedule_tick(server, pos, state.block(), 4);
        server.set_block(pos, set(state, "triggered", "true"), 2);
    } else if !should && triggered {
        server.set_block(pos, set(state, "triggered", "false"), 2);
    }
}

/// `CrafterBlock.neighborChanged` (`CrafterBlock`): the crafter reads only
/// the signal at its own position (the dispenser also checks UP). A rising edge
/// schedules the 4-tick crafting tick and sets `TRIGGERED`; a falling edge clears
/// `TRIGGERED` and `CRAFTING`. `CrafterBlockEntity.setTriggered` writes the
/// block entity's `triggered` data slot.
pub fn crafter_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let should = has_neighbor_signal(&*server, pos);
    let triggered = prop(state, "triggered") == Some("true");
    if should && !triggered {
        super::schedule_tick(server, pos, state.block(), 4);
        server.set_block(pos, set(state, "triggered", "true"), 2);
        set_crafter_triggered(server, pos, 1);
    } else if !should && triggered {
        server.set_block(pos, set(set(state, "triggered", "false"), "crafting", "false"), 2);
        set_crafter_triggered(server, pos, 0);
    }
}

/// `CrafterBlockEntity.setTriggered` (`CrafterBlockEntity`): the block
/// entity's `triggered` data slot (`CrafterBlockEntity`).
fn set_crafter_triggered(server: &mut impl LevelAccess, pos: BlockPos, value: i32) {
    let mut be = server.world().block_entity(pos).cloned().unwrap_or_default();
    be.insert("triggered", Tag::Int(value));
    server.world_mut().set_block_entity(pos, be);
}

/// `CrafterBlock.tick` → `dispenseFrom` (`CrafterBlock`) for a crafter
/// whose 3x3 grid is empty: `getPotentialResults` returns nothing, so `levelEvent(1050,
/// pos, 0)`. Returns `false` when a slot holds an item, which needs the recipe table and
/// item spawns and therefore goes to the host.
pub fn crafter_tick_empty(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    let items = server.world().block_entity(pos).map(|be| crate::items_nbt::items_from_be(be, 9)).unwrap_or_default();
    if items.iter().any(|s| !s.is_empty()) {
        return false;
    }
    server.broadcast_level_event_at(1050, pos, 0);
    true
}


/// `DispenserBlock.tick` → `dispenseFrom` (`DispenserBlock`) for a dispenser or dropper whose 9 slots are
/// empty: `getRandomSlot` is -1, so `levelEvent(1001, pos, 0)`, then `gameEvent(BLOCK_ACTIVATE,
/// pos, of(blockState))` for BOTH blocks (the 26.4 oracle emits it for an empty dropper too).
/// A missing block entity is an empty one here (vanilla's `setBlock` creates it). Returns `false` when a slot holds an
/// item, which dispenses through the host (`DispenseItemBehavior` spawns entities).
pub fn dispenser_tick_empty(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let items = server.world().block_entity(pos).map(|be| crate::items_nbt::items_from_be(be, 9)).unwrap_or_default();
    if items.iter().any(|s| !s.is_empty()) {
        return false;
    }
    server.broadcast_level_event_at(1001, pos, 0);
    server.game_event_at(GameEvent::BLOCK_ACTIVATE, pos, GameEventCtx::of_state(Some(state)));
    true
}

/// `CopperBulbBlock.checkAndFlip` (`CopperBulbBlock`): when the signal
/// differs from `POWERED`, an unpowered bulb cycles `LIT` and plays its turn-on or
/// turn-off sound (`Level.playSound`, volume and pitch 1.0). `POWERED` takes the signal.
pub fn copper_bulb_check_and_flip(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    let powered = prop(state, "powered") == Some("true");
    if signal == powered {
        return;
    }
    let mut next = state;
    if !powered {
        let lit = prop(state, "lit") != Some("true");
        next = set(state, "lit", bool_str(lit));
        let sound = if lit { "minecraft:block.copper_bulb.turn_on" } else { "minecraft:block.copper_bulb.turn_off" };
        server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    }
    server.set_block(pos, set(next, "powered", bool_str(signal)), 3);
}

/// `DoorBlock.neighborChanged` (DoorBlock): the signal at this half
/// or at the other half drives `POWERED` and `OPEN` together. A notifying door of
/// the same type is ignored (`!defaultBlockState().is(block)`).
pub fn door_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: &str) {
    if source == state.block().name() {
        return;
    }
    let other = if prop(state, "half") == Some("upper") {
        offset(pos, dir::DOWN)
    } else {
        offset(pos, dir::UP)
    };
    let signal = has_neighbor_signal(&*server, pos) || has_neighbor_signal(&*server, other);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    if signal != (prop(state, "open") == Some("true")) {
        let other_state = server.get_block(other);
        let other_same_door = other_state.block() == state.block()
            && prop(other_state, "half") != prop(state, "half");
        let other_already_updated = other_same_door
            && prop(other_state, "powered") == Some(bool_str(signal))
            && prop(other_state, "open") == Some(bool_str(signal));
        if !other_already_updated {
            let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
            server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).door(signal), 1.0, pitch);
            server.game_event_at(open_close_event(signal), pos, GameEventCtx::of_source(None));
        }
    }
    let next = set(set(state, "powered", bool_str(signal)), "open", bool_str(signal));
    server.set_block(pos, next, 2);
}

/// `TrapDoorBlock.neighborChanged` (TrapDoorBlock). `OPEN` follows the
/// signal; the sound and game event of `playSound` run only when `OPEN`
/// changes. The block is then set with flags 2 and a waterlogged trapdoor reschedules
/// its water tick.
pub fn trapdoor_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    let mut next = state;
    if signal != (prop(state, "open") == Some("true")) {
        next = set(state, "open", bool_str(signal));
        let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
        server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).trapdoor(signal), 1.0, pitch);
        server.game_event_at(open_close_event(signal), pos, GameEventCtx::of_source(None));
    }
    server.set_block(pos, set(next, "powered", bool_str(signal)), 2);
    super::waterlogged_retick(server, pos, next);
}

/// `FenceGateBlock.neighborChanged` (FenceGateBlock): `POWERED` and
/// `OPEN` both follow the signal; the sound and game event run only when the old
/// `OPEN` differs from the signal.
pub fn fence_gate_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let power = has_neighbor_signal(&*server, pos);
    if power == (prop(state, "powered") == Some("true")) {
        return;
    }
    let value = bool_str(power);
    server.set_block(pos, set(set(state, "powered", value), "open", value), 2);
    if power != (prop(state, "open") == Some("true")) {
        let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
        server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).fence_gate(power), 1.0, pitch);
        server.game_event_at(open_close_event(power), pos, GameEventCtx::of_source(None));
    }
}

fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn open_close_event(open: bool) -> GameEvent {
    if open { GameEvent::BLOCK_OPEN } else { GameEvent::BLOCK_CLOSE }
}

/// Sound family of a door, trapdoor or fence gate: `BlockSetType` (doors and
/// trapdoors, `BlockSetType`) and `WoodType` (fence gates,
/// `WoodType`) pick the `SoundEvents` id from the wood or metal.
#[derive(Clone, Copy)]
enum SoundFamily {
    Wooden,
    Cherry,
    Bamboo,
    Nether,
    Iron,
    Copper,
}

/// `BlockSetType.doorOpen`/`doorClose` for `block` (`DoorBlock.playSound`,
/// `DoorBlock`) — the same rows the redstone door path plays.
pub fn door_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).door(open)
}

/// `BlockSetType.trapdoorOpen`/`trapdoorClose` (`TrapDoorBlock`).
pub fn trapdoor_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).trapdoor(open)
}

/// `WoodType.fenceGateOpen`/`fenceGateClose` (`FenceGateBlock`).
pub fn fence_gate_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).fence_gate(open)
}

impl SoundFamily {
    fn of(block: &str) -> Self {
        let name = block.strip_prefix("minecraft:").unwrap_or(block);
        if name.starts_with("iron_") {
            Self::Iron
        } else if name.contains("copper_") {
            Self::Copper
        } else if name.starts_with("cherry_") {
            Self::Cherry
        } else if name.starts_with("bamboo_") {
            Self::Bamboo
        } else if name.starts_with("crimson_") || name.starts_with("warped_") {
            Self::Nether
        } else {
            Self::Wooden
        }
    }

    /// `BlockSetType.doorOpen` / `doorClose`.
    fn door(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden => ("minecraft:block.wooden_door.open", "minecraft:block.wooden_door.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_door.open", "minecraft:block.cherry_wood_door.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_door.open", "minecraft:block.bamboo_wood_door.close"),
            Self::Nether => ("minecraft:block.nether_wood_door.open", "minecraft:block.nether_wood_door.close"),
            Self::Iron => ("minecraft:block.iron_door.open", "minecraft:block.iron_door.close"),
            Self::Copper => ("minecraft:block.copper_door.open", "minecraft:block.copper_door.close"),
        };
        if open { opened } else { closed }
    }

    /// `BlockSetType.trapdoorOpen` / `trapdoorClose`.
    fn trapdoor(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden => ("minecraft:block.wooden_trapdoor.open", "minecraft:block.wooden_trapdoor.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_trapdoor.open", "minecraft:block.cherry_wood_trapdoor.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_trapdoor.open", "minecraft:block.bamboo_wood_trapdoor.close"),
            Self::Nether => ("minecraft:block.nether_wood_trapdoor.open", "minecraft:block.nether_wood_trapdoor.close"),
            Self::Iron => ("minecraft:block.iron_trapdoor.open", "minecraft:block.iron_trapdoor.close"),
            Self::Copper => ("minecraft:block.copper_trapdoor.open", "minecraft:block.copper_trapdoor.close"),
        };
        if open { opened } else { closed }
    }

    /// `WoodType.fenceGateOpen` / `fenceGateClose`. No iron or copper fence gate
    /// exists, so only the wood families reach the gate rows.
    fn fence_gate(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden | Self::Iron | Self::Copper => ("minecraft:block.fence_gate.open", "minecraft:block.fence_gate.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_fence_gate.open", "minecraft:block.cherry_wood_fence_gate.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_fence_gate.open", "minecraft:block.bamboo_wood_fence_gate.close"),
            Self::Nether => ("minecraft:block.nether_wood_fence_gate.open", "minecraft:block.nether_wood_fence_gate.close"),
        };
        if open { opened } else { closed }
    }
}

#[cfg(test)]
mod redstone_lut_tests {
    use super::*;

    #[test]
    fn redstone_meta_matches_reference_across_every_block_state() {
        for id in 0..BlockState::count() {
            let state = BlockState(id as u16);
            let block = state.block();
            let name = block.name();
            let m = meta(state);

            let ref_wire = name == redstone_wire::NAME;
            assert_eq!(m.is_wire(), ref_wire, "is_wire mismatch for {name} ({id})");
            assert_eq!(redstone_wire::is_wire(state), ref_wire);

            let ref_source = super::super::misc::is_pressure_plate(block)
                || name.ends_with("_button")
                || name.ends_with("lightning_rod")
                || matches!(
                    name,
                    "minecraft:trapped_chest"
                        | "minecraft:detector_rail"
                        | "minecraft:daylight_detector"
                        | "minecraft:sculk_sensor"
                        | "minecraft:calibrated_sculk_sensor"
                        | "minecraft:target"
                        | "minecraft:lectern"
                        | "minecraft:redstone_torch"
                        | "minecraft:redstone_wall_torch"
                        | "minecraft:jukebox"
                        | "minecraft:tripwire_hook"
                        | "minecraft:redstone_block"
                        | "minecraft:lever"
                        | "minecraft:observer"
                        | "minecraft:repeater"
                        | "minecraft:comparator"
                );
            assert_eq!(m.is_signal_source(), ref_source, "is_signal_source mismatch for {name}");

            let powered = prop(state, "powered") == Some("true");
            let on = |b: bool| if b { 15 } else { 0 };
            let pwr = || prop(state, "power").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
            let ref_own = match name {
                "minecraft:redstone_block" => 15,
                "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" => on(prop(state, "lit") == Some("true")),
                "minecraft:repeater" | "minecraft:observer" | "minecraft:tripwire_hook" | "minecraft:lever"
                | "minecraft:lectern" | "minecraft:detector_rail" => on(powered),
                "minecraft:target"
                | "minecraft:daylight_detector"
                | "minecraft:redstone_wire"
                | "minecraft:sculk_sensor"
                | "minecraft:calibrated_sculk_sensor" => pwr(),
                n if n.ends_with("_weighted_pressure_plate") => pwr(),
                n if n.ends_with("lightning_rod") || n.ends_with("_button") || n.ends_with("_pressure_plate") => on(powered),
                _ => 0,
            };
            assert_eq!(own_signal(state), ref_own, "own_signal mismatch for {name} ({id})");

            if ref_wire {
                assert_eq!(redstone_wire::power(state), pwr());
                for t in 0..16usize {
                    let expected = set(state, "power", &t.to_string());
                    let got = super::super::redstone_wire_power::wire_with_power(state, t);
                    assert_eq!(got, expected, "wire_with_power({id}, {t})");
                }
            }
        }
    }
}
