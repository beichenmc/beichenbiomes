//! Sculk catalyst — port of `SculkCatalystBlock`
//! and `block/entity/SculkCatalystBlockEntity` (26.2).
//!
//! The block entity owns a level [`SculkSpreader`] (`createLevelSpreader`,
//! `SculkCatalystBlockEntity` via `SculkSpreader`) and a
//! `CatalystListener` (radius 8, `BY_DISTANCE`). A dying living
//! entity posts `ENTITY_DIE`; each listening catalyst within range runs
//! `CatalystListener.handleGameEvent`: the first catalyst to see
//! a mob that has not yet had its experience consumed adds the mob's
//! experience as charge cursors at `containing(sourcePos + (0, 0.5, 0))` and
//! blooms (`bloom`). The block entity ticks its
//! spreader every game tick with `spreadVeins = true` (`serverTick`).
//!
//! The experience reward itself is computed by the host at the death site,
//! where the loot context is in scope (`mobs::die`), and drained synchronously
//! through [`World::catalyst_hit_scratch`] right after the `ENTITY_DIE` post
//! returns — the same moment vanilla calls `getExperienceReward` from inside
//! `handleGameEvent`. The `experience_consumed` flag on the dying entity is
//! `LivingEntity.skipDropExperience`/`wasExperienceConsumed` (`LivingEntity
//!  Java`, gate).
//!
//! Not in this module (documented): the `SCULK_SOUL` bloom particle
//! (`level.sendParticles`) and the `KILL_MOB_NEAR_SCULK_CATALYST`
//! advancement.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::game_event::{DeliveryMode, GameEvent, GameEventCtx, Listener, ListenerTarget, PositionSource, SourceFlags};
use crate::state::World;
use crate::sculk_spreader::{update_cursors, ChargeCursor, SpreaderConfig};
use crate::update::flags;

/// `SculkCatalystBlockEntity.CatalystListener.getListenerRadius`.
pub const LISTENER_RADIUS: i32 = 8;
/// `CatalystListener.PULSE_TICKS` (`SculkCatalystBlockEntity`).
pub const PULSE_TICKS: i32 = 8;

/// `SculkCatalystBlock.PULSE` = `BlockStateProperties.BLOOM`.
pub fn is_catalyst(name: &str) -> bool {
    name == "minecraft:sculk_catalyst"
}

/// The catalyst's spreader cursors (`SculkSpreader.cursors`).
#[derive(Clone, Debug, Default)]
pub struct SculkCatalyst {
    pub cursors: Vec<ChargeCursor>,
}

impl SculkCatalyst {
    /// `SculkSpreader.load` (`SculkSpreader`) rejects an oversized
    /// list or any invalid cursor as a whole.
    pub fn from_nbt(tag: &Compound) -> Self {
        let Some(list) = tag.get_list("cursors") else {
            return Self::default();
        };
        if list.len() > 32 {
            return Self::default();
        }
        let Some(cursors) = list
            .iter()
            .map(|entry| match entry {
                Tag::Compound(cursor) => cursor_from_nbt(cursor),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
        else {
            return Self::default();
        };
        Self { cursors }
    }

    /// `SculkSpreader.save` (`SculkSpreader`).
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        let cursors: Vec<Tag> = self
            .cursors
            .iter()
            .map(|cursor| Tag::Compound(cursor_to_nbt(cursor)))
            .collect();
        tag.insert("cursors", Tag::List(mc_nbt::List::from(cursors)));
        tag
    }
}

fn cursor_from_nbt(c: &Compound) -> Option<ChargeCursor> {
    let pos = c
        .get_int_array("pos")
        .and_then(|pos| (pos.len() == 3).then(|| BlockPos::new(pos[0], pos[1], pos[2])))
        .or_else(|| {
            let pos = c.get_compound("pos")?;
            Some(BlockPos::new(
                int(pos.get("x"))?,
                int(pos.get("y"))?,
                int(pos.get("z"))?,
            ))
        })?;
    let charge = int(c.get("charge")).unwrap_or(0);
    let decay_delay = int(c.get("decay_delay")).unwrap_or(1);
    let update_delay = int(c.get("update_delay")).unwrap_or(0);
    if !(0..=1000).contains(&charge) || !(0..=1).contains(&decay_delay) || update_delay < 0 {
        return None;
    }
    let facings = match c.get("facings") {
        None => None,
        Some(Tag::List(list)) => {
            let mut bits = 0u8;
            for entry in list.iter() {
                let Tag::String(name) = entry else {
                    return None;
                };
                bits |= 1 << dir::from_name(name)?;
            }
            Some(bits)
        }
        Some(legacy) => {
            let bits = int(Some(legacy))?;
            (bits >= 0).then_some(bits as u8)
        }
    };
    Some(ChargeCursor {
        pos,
        charge,
        decay_delay,
        update_delay,
        facings,
    })
}

fn cursor_to_nbt(cur: &ChargeCursor) -> Compound {
    let mut c = Compound::new();
    c.insert("pos", Tag::IntArray(vec![cur.pos.x, cur.pos.y, cur.pos.z]));
    if cur.charge != 0 {
        c.insert("charge", Tag::Int(cur.charge));
    }
    if cur.decay_delay != 1 {
        c.insert("decay_delay", Tag::Int(cur.decay_delay));
    }
    if cur.update_delay != 0 {
        c.insert("update_delay", Tag::Int(cur.update_delay));
    }
    if let Some(facings) = cur.facings {
        let directions: Vec<Tag> = dir::ALL
            .iter()
            .filter(|direction| facings & (1 << **direction) != 0)
            .map(|direction| Tag::String(dir::name(*direction).to_string()))
            .collect();
        c.insert("facings", Tag::List(mc_nbt::List::from(directions)));
    }
    c
}

fn int(t: Option<&Tag>) -> Option<i32> {
    match t? {
        Tag::Int(i) => Some(*i),
        Tag::Short(s) => Some(*s as i32),
        Tag::Byte(b) => Some(*b as i32),
        Tag::Long(l) => Some(*l as i32),
        _ => None,
    }
}

fn listener_for(pos: BlockPos) -> Listener {
    Listener {
        source: PositionSource::Block(pos),
        radius: LISTENER_RADIUS,
        delivery: DeliveryMode::ByDistance,
        target: ListenerTarget::Vibration { pos },
        handle: handle_listener,
    }
}

/// `CatalystListener.handleGameEvent` (`SculkCatalystBlockEntity`)
/// for the delivery half: an `ENTITY_DIE` from a living source is recorded as a
/// hit for the host to resolve (the reward and the consumption are host-side,
/// see the module doc). Returns true for every living `ENTITY_DIE`, as vanilla.
fn handle_listener(
    world: &mut World,
    listener: &Listener,
    event: GameEvent,
    _ctx: &GameEventCtx,
    source_pos: Vec3,
    source: Option<SourceFlags>,
    _game_time: i64,
    _back_signals: &crate::game_event::BackSignals,
) -> bool {
    let ListenerTarget::Vibration { pos } = listener.target else {
        return false;
    };
    if event != GameEvent::ENTITY_DIE || !source.is_some_and(|s| s.living) {
        return false;
    }
    world.catalyst_hit_scratch.push(CatalystHit { catalyst: pos, source_pos });
    true
}

/// One catalyst hit on a dying living entity, drained by the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CatalystHit {
    /// The catalyst's position (`CatalystListener.positionSource`).
    pub catalyst: BlockPos,
    /// The death position (`sourcePosition`).
    pub source_pos: Vec3,
}

/// `CatalystListener.handleGameEvent`'s spread half:
/// `addCursors(containing(sourcePos + (0, 0.5, 0)), experienceWouldDrop)`.
pub fn add_hit_cursors(world: &mut World, hit: CatalystHit, experience: i32) {
    let origin = BlockPos::new(
        hit.source_pos.x.floor() as i32,
        (hit.source_pos.y + 0.5).floor() as i32,
        hit.source_pos.z.floor() as i32,
    );
    if let Some(cat) = world.sculk_catalyst_mut(hit.catalyst) {
        crate::sculk_spreader::add_cursors(&mut cat.cursors, origin, experience);
    }
}

/// `CatalystListener.bloom` (`SculkCatalystBlockEntity`):
/// PULSE on (flag 3), the 8-tick reset, and the bloom sound. The particle is
/// not modelled.
pub fn bloom<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState, random_f32: f32) {
    let _ = access.set_block(pos, crate::blocks::set(state, "bloom", "true"), flags::UPDATE_ALL);
    if let Some(block) = mc_data::block::Block::from_name(state.block().name()) {
        access.schedule_block_tick(pos, block, PULSE_TICKS, 0);
    }
    access.broadcast_sound_at(pos, "minecraft:block.sculk_catalyst.bloom", 2.0, 0.6 + random_f32 * 0.4);
}

/// Post a game event and return the catalyst hits it produced, in delivery
/// order (`GameEventDispatcher.post` runs BY_DISTANCE delivery synchronously,
/// `GameEventDispatcher`). The hits live on the world only for the
/// duration of this call.
pub fn post_collect<A: LevelAccess>(access: &mut A, event: GameEvent, pos: Vec3, ctx: GameEventCtx) -> Vec<CatalystHit> {
    access.game_event(event, pos, ctx);
    std::mem::take(&mut access.world_mut().catalyst_hit_scratch)
}

/// One resolved catalyst hit (`CatalystListener.handleGameEvent`,
/// `SculkCatalystBlockEntity`): when the experience is not yet
/// consumed, add the cursors (if the mob drops experience and the reward is
/// positive), mark it consumed and bloom. Returns whether this hit consumed
/// the experience (vanilla's `skipDropExperience`).
pub fn apply_hit<A: LevelAccess>(access: &mut A, hit: CatalystHit, experience: i32, drops: bool) -> bool {
    if drops && experience > 0 {
        add_hit_cursors(access.world_mut(), hit, experience);
    }
    let state = access.get_block(hit.catalyst);
    let roll = crate::blocks::misc::level_next_f32(access);
    bloom(access, hit.catalyst, state, roll);
    true
}

/// `SculkCatalystBlock.tick` (`SculkCatalystBlock`): clear PULSE.
pub fn scheduled_tick<A: LevelAccess>(access: &mut A, pos: BlockPos, state: BlockState) {
    if state.property("bloom") == Some("true") {
        let _ = access.set_block(pos, crate::blocks::set(state, "bloom", "false"), flags::UPDATE_ALL);
    }
}

/// `SculkCatalystBlockEntity.serverTick` for every catalyst of a
/// level: `updateCursors(level, pos, level.getRandom(), true)`.
pub fn tick_catalysts<A: LevelAccess>(access: &mut A) {
    let mut i = 0;
    loop {
        let pos = match access.world().sculk_catalysts.get(i) {
            Some((p, c)) => {
                if c.cursors.is_empty() {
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
        let mut cursors = std::mem::take(&mut access.world_mut().sculk_catalysts[i].1.cursors);
        let mut rng = access.world_ticks().random.clone();
        update_cursors(&mut cursors, access, pos, &mut rng, SpreaderConfig::LEVEL, true);
        access.world_ticks_mut().random = rng;
        if let Some(entry) = access.world_mut().sculk_catalysts.get_mut(i) {
            entry.1.cursors = cursors;
        }
        i += 1;
    }
}

impl World {
    /// `World.sculk_catalysts` lookup.
    pub fn sculk_catalyst_mut(&mut self, pos: BlockPos) -> Option<&mut SculkCatalyst> {
        self.sculk_catalysts.iter_mut().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    /// `SculkCatalystBlock.newBlockEntity` + `addGameEventListener`.
    pub fn ensure_sculk_catalyst(&mut self, pos: BlockPos) {
        if self.sculk_catalysts.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let c = self.block_entity(pos).map(SculkCatalyst::from_nbt).unwrap_or_default();
        self.sculk_catalysts.push((pos, c));
        self.register_game_event_listener(listener_for(pos));
    }

    /// `LevelChunk`:
    /// discard the BE and unregister its listener.
    pub fn remove_sculk_catalyst(&mut self, pos: BlockPos) {
        if let Some(idx) = self.sculk_catalysts.iter().position(|(p, _)| *p == pos) {
            self.sculk_catalysts.remove(idx);
            self.unregister_game_event_listener(&listener_for(pos));
        }
    }

    /// Register the listeners of the catalysts in a freshly loaded chunk.
    pub fn register_sculk_catalysts_in_chunk(&mut self, chunk: ChunkPos) {
        let found: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:sculk_catalyst" | "sculk_catalyst")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if found.is_empty() {
            return;
        }
        let existing: rustc_hash::FxHashSet<BlockPos> =
            self.sculk_catalysts.iter().map(|(q, _)| *q).collect();
        for (p, tag) in found {
            if existing.contains(&p) {
                continue;
            }
            self.sculk_catalysts.push((p, SculkCatalyst::from_nbt(&tag)));
            self.register_game_event_listener(listener_for(p));
        }
    }

    /// Persist and drop the catalysts of a chunk that is about to unload.
    pub fn unload_sculk_catalysts_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<BlockPos> = self
            .sculk_catalysts
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, _)| *p)
            .collect();
        for p in going {
            persist_catalyst(self, p);
            self.remove_sculk_catalyst(p);
        }
    }
}

/// `SculkSpreader.save`: the `cursors` list into the BE compound.
pub fn persist_catalyst(world: &mut World, pos: BlockPos) {
    let Some(cat) = world.sculk_catalysts.iter().find(|(p, _)| *p == pos).map(|(_, c)| c.clone()) else {
        return;
    };
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String("minecraft:sculk_catalyst".to_string()));
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
    }
    let list: Vec<Tag> = cat.cursors.iter().map(|c| Tag::Compound(cursor_to_nbt(c))).collect();
    tag.insert("cursors", Tag::List(mc_nbt::List::from(list)));
    world.set_block_entity(pos, tag);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ChargeCursor.CODEC` round-trip (`SculkSpreader`).
    #[test]
    fn cursor_nbt_round_trip() {
        let cur = ChargeCursor {
            pos: BlockPos::new(3, 64, -2),
            charge: 420,
            update_delay: 2,
            decay_delay: 0,
            facings: Some(0b000101),
        };
        let back = cursor_from_nbt(&cursor_to_nbt(&cur)).expect("decode");
        assert_eq!(back, cur);
        let none = ChargeCursor { facings: None, ..cur };
        assert_eq!(cursor_from_nbt(&cursor_to_nbt(&none)).expect("decode").facings, None);
    }

    #[test]
    fn catalyst_name() {
        assert!(is_catalyst("minecraft:sculk_catalyst"));
        assert!(!is_catalyst("minecraft:sculk"));
    }
}
