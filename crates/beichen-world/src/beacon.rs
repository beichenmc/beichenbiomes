//! Beacon block entity state — port of
//! `BeaconBlockEntity` (26.2).
//!
//! World-side half: the persisted powers, the beam walk that gates the level
//! scan, the 4-layer pyramid scan (`updateBase`), and effect validation. The
//! host (`beichen-server::gameplay::beacon`) owns the 80-tick cadence, the
//! effect application to players, and the sounds, because those touch players.
//!
//! Beam colour is not modelled. Vanilla's `BeaconBeamOwner.Section` colour only
//! splits sections for the client renderer, which runs its own copy of this
//! tick; the server only needs whether the beam is open (`beamSections`
//! non-empty), which is independent of colour.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use crate::state::World;

/// `BeaconBlockEntity.LEVELS_NEEDED_FOR_SECONDARY`.
pub const LEVELS_NEEDED_FOR_SECONDARY: i32 = 4;
/// `BeaconBlockEntity.BLOCKS_CHECK_PER_TICK`: beam cells read per tick.
pub const BLOCKS_CHECK_PER_TICK: i32 = 10;

/// `BeaconBlockEntity.BEACON_EFFECTS`, by mob-effect name. The index
/// is the tier; `required_levels_for` returns `index + 1`.
const BEACON_EFFECTS: [&[&str]; 4] = [
    &["minecraft:speed", "minecraft:haste"],
    &["minecraft:resistance", "minecraft:jump_boost"],
    &["minecraft:strength"],
    &["minecraft:regeneration"],
];

/// `BeaconBlockEntity.getRequiredLevelsFor` by effect name: the
/// tier index + 1, `0` for no effect, and `i32::MAX` for an effect outside the
/// tier table.
pub fn required_levels_for(effect: Option<&str>) -> i32 {
    let Some(name) = effect else { return 0 };
    for (i, tier) in BEACON_EFFECTS.iter().enumerate() {
        if tier.contains(&name) {
            return i as i32 + 1;
        }
    }
    i32::MAX
}

/// `BeaconBlockEntity.validateEffects`. A secondary needs a full
/// pyramid; both powers must fit the level; regeneration is secondary-only;
/// and the secondary must be empty, regeneration, or the primary itself (which
/// amplifies it).
pub fn validate_effects(primary: Option<&str>, secondary: Option<&str>, levels: i32) -> bool {
    if secondary.is_some() && levels < LEVELS_NEEDED_FOR_SECONDARY {
        return false;
    }
    let primary_level = required_levels_for(primary);
    let secondary_level = required_levels_for(secondary);
    if primary_level > levels || secondary_level > levels {
        return false;
    }
    if primary_level >= LEVELS_NEEDED_FOR_SECONDARY {
        return false;
    }
    secondary_level == 0 || secondary_level >= LEVELS_NEEDED_FOR_SECONDARY || primary == secondary
}

/// `BeaconBlockEntity.updateBase`: the number of complete pyramid
/// layers around the beacon, at most 4. Layer `k` (1-based) is the
/// `(2k+1)²` square `k` blocks below, and every cell must be in
/// `minecraft:beacon_base_blocks`. A full pyramid reads 9+25+49+81 = 164 cells.
pub fn update_base(server: &impl LevelAccess, x: i32, y: i32, z: i32) -> i32 {
    let mut levels = 0;
    for step in 1..=4 {
        let ly = y - step;
        if ly < server.min_y() {
            break;
        }
        let mut is_ok = true;
        'layer: for lx in (x - step)..=(x + step) {
            for lz in (z - step)..=(z + step) {
                let state = server.get_block(BlockPos::new(lx, ly, lz));
                if !state.is_in_tag("minecraft:beacon_base_blocks") {
                    is_ok = false;
                    break 'layer;
                }
            }
        }
        if !is_ok {
            break;
        }
        levels = step;
    }
    levels
}

/// Does `state` light-block the beam? `getLightDampening() >= 15 && !BEDROCK`
/// (`BeaconBlockEntity`): such a cell ends an open beam.
fn blocks_beam(state: BlockState) -> bool {
    state.physics().light_dampening >= 15 && state.block().name() != "minecraft:bedrock"
}

/// Is `state` a `BeaconBeamBlock` (`BeaconBeamBlock`)? The beacon itself
/// and every stained or plain glass block (and their panes) are; these open a
/// section rather than end one.
fn is_beam_block(state: BlockState) -> bool {
    let name = state.block().name();
    name == "minecraft:beacon"
        || name == "minecraft:glass"
        || name == "minecraft:glass_pane"
        || name == "minecraft:tinted_glass"
        || name.ends_with("_stained_glass")
        || name.ends_with("_stained_glass_pane")
}

/// The beam walk over one tick (`BeaconBlockEntity.tick`), in the
/// simplified form that matters to the server: at most `BLOCKS_CHECK_PER_TICK`
/// cells, starting above `last_check_y`. Returns true once the walk reached
/// `top`, the heightmap surface, meaning `beamSections` is now committed.
///
/// `open` is the running `checkingBeamSections` non-emptiness; an opaque cell
/// with no open section (or any blocking cell) clears it and ends the walk.
pub fn tick_beam(server: &impl LevelAccess, beacon: &mut Beacon, pos: BlockPos, top: i32) -> bool {
    if beacon.last_check_y < pos.y {
        beacon.checking_open = false;
        beacon.last_check_y = pos.y - 1;
    }
    let mut check_y = beacon.last_check_y + 1;
    let mut open = beacon.checking_open;
    for _ in 0..BLOCKS_CHECK_PER_TICK {
        if check_y > top {
            break;
        }
        let state = server.get_block(BlockPos::new(pos.x, check_y, pos.z));
        if is_beam_block(state) {
            open = true;
        } else if !open || blocks_beam(state) {
            // `checkingBeamSections.clear(); lastCheckY = lastSetBlock; break;`
            // : the walk is over with no open beam.
            open = false;
            beacon.last_check_y = top;
            break;
        }
        check_y += 1;
        beacon.last_check_y = check_y - 1;
    }
    beacon.checking_open = open;
    if beacon.last_check_y >= top {
        beacon.last_check_y = server.min_y() - 1;
        beacon.beam_open = open;
        return true;
    }
    false
}

/// Persisted and runtime state of one beacon (`BeaconBlockEntity` fields).
#[derive(Clone, Debug, Default)]
pub struct Beacon {
    /// `primaryPower` — a mob-effect name, or `None`.
    pub primary: Option<&'static str>,
    /// `secondaryPower`.
    pub secondary: Option<&'static str>,
    /// `levels` — recomputed every 80 ticks, not loaded from NBT.
    pub levels: i32,
    /// `beamSections` non-empty: the committed beam reaches the sky.
    pub beam_open: bool,
    /// `checkingBeamSections` non-empty: the walk so far is unobstructed.
    pub checking_open: bool,
    /// `lastCheckY`.
    pub last_check_y: i32,
}

/// Map a `minecraft:mob_effect` name to the static name used by the tier
/// table, or `None` for an unknown or invalid effect — `loadEffect`
/// (only tier effects are kept) and `filterEffect`
/// share this narrowing.
pub fn filter_effect(tag: Option<&str>) -> Option<&'static str> {
    let name = tag?;
    BEACON_EFFECTS
        .iter()
        .flat_map(|t| t.iter())
        .find(|e| **e == name)
        .copied()
}

impl Beacon {
    /// `loadAdditional`: `primary_effect` / `secondary_effect`.
    /// `levels` and the beam state are transient and start at their defaults.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut beacon = Self::default();
        beacon.load_from_nbt(tag);
        beacon
    }

    /// `loadAdditional` on the existing beacon: the effects are read; `levels`,
    /// the beam walk and `lastCheckY` stay as the live tick left them.
    pub fn load_from_nbt(&mut self, tag: &Compound) {
        self.primary = filter_effect(tag.get_str("primary_effect"));
        self.secondary = filter_effect(tag.get_str("secondary_effect"));
    }

    /// `saveAdditional` (`BeaconBlockEntity`): the two powers and `Levels`.
    /// Vanilla writes `Levels` but does not read it back in `loadAdditional`.
    pub fn write_nbt(&self, tag: &mut Compound) {
        match self.primary {
            Some(name) => tag.insert("primary_effect", Tag::String(name.to_string())),
            None => tag.remove("primary_effect"),
        };
        match self.secondary {
            Some(name) => tag.insert("secondary_effect", Tag::String(name.to_string())),
            None => tag.remove("secondary_effect"),
        };
        tag.put_int("Levels", self.levels);
    }
}

impl World {
    /// Register the beacon BE at `pos` if missing, loading from NBT.
    pub fn ensure_beacon(&mut self, pos: BlockPos) {
        if self.beacons.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let b = self.block_entity(pos).map(Beacon::from_nbt).unwrap_or_default();
        self.beacons.push((pos, b));
    }

    pub fn remove_beacon(&mut self, pos: BlockPos) {
        // `setRemoved` (`BeaconBlockEntity`) plays
        // `BEACON_DEACTIVATE` whenever the block entity goes away. The world
        // crate cannot play sounds, so the position queues up and the host
        // drains it via [`World::take_removed_beacons`].
        if let Some(index) = self.beacons.iter().position(|(p, _)| *p == pos) {
            self.beacons_removed.push(pos);
            self.beacons.remove(index);
        }
    }

    /// Drain the `setRemoved` sound queue ([`World::remove_beacon`]).
    pub fn take_removed_beacons(&mut self) -> Vec<BlockPos> {
        std::mem::take(&mut self.beacons_removed)
    }

    pub fn beacon(&self, pos: BlockPos) -> Option<&Beacon> {
        self.beacons.iter().find(|(p, _)| *p == pos).map(|(_, b)| b)
    }

    pub fn beacon_mut(&mut self, pos: BlockPos) -> Option<&mut Beacon> {
        self.beacons.iter_mut().find(|(p, _)| *p == pos).map(|(_, b)| b)
    }

    /// Scan a freshly loaded chunk for beacon BEs.
    pub fn register_beacons_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:beacon" | "beacon")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.beacons.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.beacons.push((p, Beacon::from_nbt(&tag)));
        }
    }

    /// Persist and drop beacon BEs whose chunk is about to unload.
    pub fn unload_beacons_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, Beacon)> = self
            .beacons
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, b)| (*p, b.clone()))
            .collect();
        for (p, b) in &going {
            self.persist_beacon(*p, b);
        }
        self.beacons.retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Write the beacon state into its stored compound (`BeaconBlockEntity.saveAdditional`),
    /// creating `id` and the position when absent. Shared by the chunk-unload sweep and
    /// the autosave/shutdown persist.
    pub fn persist_beacon(&mut self, pos: BlockPos, b: &Beacon) {
        let mut tag = self.block_entity(pos).cloned().unwrap_or_else(Compound::new);
        if tag.get_str("id").is_none() {
            tag.insert("id", Tag::String("minecraft:beacon".to_string()));
        }
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
        b.write_nbt(&mut tag);
        self.set_block_entity(pos, tag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    /// Every plain and stained glass block (and the panes) is a beam
    /// block: the beam walk opens a section instead of ending, and
    /// the physics row damps no light — the two server-visible glass
    /// behaviours for the whole family.
    #[test]
    fn every_glass_variant_passes_the_beacon_beam_and_the_light() {
        let mut names: Vec<String> = vec![
            "minecraft:glass".to_string(),
            "minecraft:glass_pane".to_string(),
            "minecraft:tinted_glass".to_string(),
        ];
        for color in [
            "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray",
            "light_gray", "cyan", "purple", "blue", "brown", "green", "red", "black",
        ] {
            names.push(format!("minecraft:{color}_stained_glass"));
            names.push(format!("minecraft:{color}_stained_glass_pane"));
        }
        for name in &names {
            let state = Block::from_name(name).expect(name).default_state();
            assert!(is_beam_block(state), "{name} opens a beacon beam section");
        }
        // Clear and stained glass damp nothing; tinted glass is the
        // family's one light stopper and is still a beam block.
        for color in [
            "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray",
            "light_gray", "cyan", "purple", "blue", "brown", "green", "red", "black",
        ] {
            let glass = Block::from_name(&format!("minecraft:{color}_stained_glass"))
                .expect("stained glass")
                .default_state();
            assert_eq!(glass.physics().light_dampening, 0, "{color} stained glass passes light");
            assert_eq!(
                glass.physics().push_reaction,
                mc_data::block::PushReaction::PushPull,
                "{color} stained glass is piston-pushable"
            );
        }
        let clear = Block::from_name("minecraft:glass").expect("glass").default_state();
        assert_eq!(clear.physics().light_dampening, 0, "clear glass passes light");
        let tinted = Block::from_name("minecraft:tinted_glass").expect("tinted").default_state();
        assert_eq!(tinted.physics().light_dampening, 15, "tinted glass stops light");
    }
}
