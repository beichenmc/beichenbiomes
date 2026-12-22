//! Note block instrument model — `NoteBlock.setInstrument`,
//! the `playNote` gate, the `triggerEvent` sound choice
//! `NoteBlock.getPitchFromNote` and
//! `NoteBlockInstrument`.
//!
//! The side effects run in two places: the click path (`NOTE_BLOCK_PLAY`, the cycle on use, the sound) in
//! `server::gameplay::note_block`, and the redstone path's block event (`triggerEvent`, the sound) in [`trigger_event`],
//! which `block_event` dispatches.
//!
//! Documented omission: the `CUSTOM_HEAD` instrument (`Type.CUSTOM`) reads the
//! skull block entity's `note_block_sound` (`SkullBlockEntity.getNoteBlockSound`),
//! which the port does not store; `sound_event` returns `None` for it, which is
//! vanilla's `soundId == null` path (`triggerEvent` returns false, no sound).

use mc_data::block::{BlockState, instruments};
use mc_data::math::BlockPos;

use crate::access::{LevelAccess, ShapeContext};

/// `NoteBlockInstrument.Type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentType {
    BaseBlock,
    MobHead,
    Custom,
}

/// `NoteBlockInstrument` constants: serialized name, sound event, type
/// Order matches the vanilla enum.
const INSTRUMENT_TABLE: &[(&str, Option<&str>, InstrumentType)] = &[
    ("harp", Some("minecraft:block.note_block.harp"), InstrumentType::BaseBlock),
    ("basedrum", Some("minecraft:block.note_block.basedrum"), InstrumentType::BaseBlock),
    ("snare", Some("minecraft:block.note_block.snare"), InstrumentType::BaseBlock),
    ("hat", Some("minecraft:block.note_block.hat"), InstrumentType::BaseBlock),
    ("bass", Some("minecraft:block.note_block.bass"), InstrumentType::BaseBlock),
    ("flute", Some("minecraft:block.note_block.flute"), InstrumentType::BaseBlock),
    ("bell", Some("minecraft:block.note_block.bell"), InstrumentType::BaseBlock),
    ("guitar", Some("minecraft:block.note_block.guitar"), InstrumentType::BaseBlock),
    ("chime", Some("minecraft:block.note_block.chime"), InstrumentType::BaseBlock),
    ("xylophone", Some("minecraft:block.note_block.xylophone"), InstrumentType::BaseBlock),
    ("iron_xylophone", Some("minecraft:block.note_block.iron_xylophone"), InstrumentType::BaseBlock),
    ("cow_bell", Some("minecraft:block.note_block.cow_bell"), InstrumentType::BaseBlock),
    ("didgeridoo", Some("minecraft:block.note_block.didgeridoo"), InstrumentType::BaseBlock),
    ("bit", Some("minecraft:block.note_block.bit"), InstrumentType::BaseBlock),
    ("banjo", Some("minecraft:block.note_block.banjo"), InstrumentType::BaseBlock),
    ("pling", Some("minecraft:block.note_block.pling"), InstrumentType::BaseBlock),
    ("trumpet", Some("minecraft:block.note_block.trumpet"), InstrumentType::BaseBlock),
    ("trumpet_exposed", Some("minecraft:block.note_block.trumpet_exposed"), InstrumentType::BaseBlock),
    ("trumpet_oxidized", Some("minecraft:block.note_block.trumpet_oxidized"), InstrumentType::BaseBlock),
    ("trumpet_weathered", Some("minecraft:block.note_block.trumpet_weathered"), InstrumentType::BaseBlock),
    ("zombie", Some("minecraft:block.note_block.imitate.zombie"), InstrumentType::MobHead),
    ("skeleton", Some("minecraft:block.note_block.imitate.skeleton"), InstrumentType::MobHead),
    ("creeper", Some("minecraft:block.note_block.imitate.creeper"), InstrumentType::MobHead),
    ("dragon", Some("minecraft:block.note_block.imitate.ender_dragon"), InstrumentType::MobHead),
    ("wither_skeleton", Some("minecraft:block.note_block.imitate.wither_skeleton"), InstrumentType::MobHead),
    ("piglin", Some("minecraft:block.note_block.imitate.piglin"), InstrumentType::MobHead),
    ("custom_head", None, InstrumentType::Custom),
];

/// The `NoteBlockInstrument` row for a serialized name.
fn row(name: &str) -> Option<(Option<&'static str>, InstrumentType)> {
    INSTRUMENT_TABLE
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, sound, ty)| (*sound, *ty))
}

/// `NoteBlockInstrument.isTunable` — the `BASE_BLOCK` type.
pub fn is_tunable(name: &str) -> bool {
    row(name).is_some_and(|(_, ty)| ty == InstrumentType::BaseBlock)
}

/// `NoteBlockInstrument.hasCustomSound` — the `CUSTOM` type.
pub fn has_custom_sound(name: &str) -> bool {
    row(name).is_some_and(|(_, ty)| ty == InstrumentType::Custom)
}

/// `NoteBlockInstrument.worksAboveNoteBlock` — every type but `BASE_BLOCK`.
pub fn works_above_note_block(name: &str) -> bool {
    row(name).is_some_and(|(_, ty)| ty != InstrumentType::BaseBlock)
}

/// `NoteBlockInstrument.getSoundEvent` (`None` for the custom-head type, see the
/// module docs).
pub fn sound_event(name: &str) -> Option<&'static str> {
    row(name).and_then(|(sound, _)| sound)
}

/// `BlockStateBase.instrument()` of a state: the serialized instrument name of
/// its physics row (`BlockStatePhysics::instrument`).
pub fn instrument_of(state: BlockState) -> &'static str {
    instruments().get(state.physics().instrument as usize).copied().unwrap_or("harp")
}

/// `state.getValue(INSTRUMENT)` of a note block: the note block's own `instrument`
/// property. The physics row above is the block's default instrument, which is not what a note plays.
pub fn note_instrument(state: BlockState) -> &'static str {
    crate::blocks::prop(state, "instrument").unwrap_or_else(|| instrument_of(state))
}

/// `NoteBlock.getPitchFromNote`: `2^((note-12)/12)`.
pub fn pitch_from_note(note: i32) -> f32 {
    (2.0f64).powf((note as f64 - 12.0) / 12.0) as f32
}

/// `NoteBlock.triggerEvent`, the block event `playNote` queues and
/// `ServerLevel.runBlockEvents` runs. A tunable instrument's pitch comes from the `note` property. The sound plays at the
/// block's centre, seeded by `level.getRandom().nextLong()`, which is drawn only when the
/// sound exists. `false` when the instrument has no sound here (the custom head, see the module docs).
pub fn trigger_event(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let instrument = note_instrument(state);
    let Some(sound) = sound_event(instrument) else {
        return false;
    };
    let pitch = if is_tunable(instrument) { pitch_from_note(note_of(state)) } else { 1.0 };
    let _seed = server.world_ticks_mut().random.next_long();
    server.broadcast_sound_at(pos, sound, NOTE_VOLUME, pitch);
    true
}

/// `NoteBlock.triggerEvent`'s `playSeededSound` volume.
const NOTE_VOLUME: f32 = 3.0;

/// Whether `name` is the note block.
pub fn is_note_block(name: &str) -> bool {
    name == "minecraft:note_block"
}

/// The `note` property (`0..=24`).
fn note_of(state: BlockState) -> i32 {
    crate::blocks::prop(state, "note").and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// `NoteBlock.setInstrument`: an instrument-bearing
/// block above wins; otherwise the block below's instrument, with a
/// `worksAboveNoteBlock` instrument below falling back to the harp.
pub fn set_instrument(world: &impl ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    let above = instrument_of(world.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)));
    if works_above_note_block(above) {
        return crate::blocks::set(state, "instrument", above);
    }
    let below = instrument_of(world.get_block(BlockPos::new(pos.x, pos.y - 1, pos.z)));
    let new_below = if works_above_note_block(below) { "harp" } else { below };
    crate::blocks::set(state, "instrument", new_below)
}
