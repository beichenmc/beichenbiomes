//! `CreakingHeartBlockEntity` (`world/level/block/entity/CreakingHeartBlockEntity`)
//! and the block-state half of `CreakingHeartBlock`
//! (`world/level/block/CreakingHeartBlock`).
//!
//! Runtime state lives in [`World::creaking_hearts`], the per-level block
//! entity list (the vault / trial-spawner convention). This module owns:
//!
//! * the persisted link (`creaking` UUID, `loadAdditional`/`saveAdditional`,
//!   ) and the runtime counters,
//! * the `max_depth 2` / `max_count 64` resin spread
//!   (`spreadResin`),
//! * the analog output (`computeAnalogOutputSignal`),
//! * the block-state `STATE` machine (`updateState`,
//!   `CreakingHeartBlock`, and `updateCreakingState`,
//!   `CreakingHeartBlockEntity`).
//!
//! The parts that need entities, sounds and level events (the protector
//! spawn, the hurt emitter, `removeProtector`) live in the host driver
//! `beichen-server`'s `gameplay::creaking_heart`, which walks
//! [`World::creaking_hearts`] as the `BLOCK_ENTITIES` system.

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, Tag};
use uuid::Uuid;

use crate::access::LevelAccess;
use crate::blocks::{self, dir};
use crate::state::World;

/// `CreakingHeartBlockEntity.MAX_DEPTH`.
pub const MAX_DEPTH: i32 = 2;
/// `CreakingHeartBlockEntity.MAX_COUNT`.
pub const MAX_COUNT: i32 = 64;
/// `CreakingHeartBlockEntity.CREAKING_ROAMING_RADIUS`.
pub const CREAKING_ROAMING_RADIUS: i32 = 32;
/// `CreakingHeartBlockEntity.DISTANCE_CREAKING_TOO_FAR`.
pub const DISTANCE_CREAKING_TOO_FAR: f64 = 34.0;
/// `CreakingHeartBlockEntity.PLAYER_DETECTION_RANGE`.
pub const PLAYER_DETECTION_RANGE: f64 = 32.0;
/// `CreakingHeartBlockEntity.UPDATE_TICKS`.
pub const UPDATE_TICKS: i32 = 20;
/// `CreakingHeartBlockEntity.UPDATE_TICKS_VARIANCE`.
pub const UPDATE_TICKS_VARIANCE: i32 = 5;
/// `CreakingHeartBlockEntity.HURT_CALL_TOTAL_TICKS`.
pub const HURT_CALL_TOTAL_TICKS: i32 = 100;
/// `CreakingHeartBlockEntity.TICKS_GRACE_PERIOD`.
pub const TICKS_GRACE_PERIOD: i64 = 30;
/// `CreakingHeartBlockEntity.SPAWN_RANGE_XZ`.
pub const SPAWN_RANGE_XZ: i32 = 16;
/// `CreakingHeartBlockEntity.SPAWN_RANGE_Y`.
pub const SPAWN_RANGE_Y: i32 = 8;
/// `CreakingHeartBlockEntity.ATTEMPTS_PER_SPAWN`.
pub const ATTEMPTS_PER_SPAWN: i32 = 5;

/// `CreakingHeartState` (`world/level/block/state/properties/CreakingHeartState`),
/// the `creaking_heart_state` block-state property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreakingHeartState {
    /// `"uprooted"` — the default state.
    Uprooted,
    /// `"dormant"`.
    Dormant,
    /// `"awake"`.
    Awake,
}

impl CreakingHeartState {
    /// `CreakingHeartState.getSerializedName`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Uprooted => "uprooted",
            Self::Dormant => "dormant",
            Self::Awake => "awake",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "uprooted" => Self::Uprooted,
            "dormant" => Self::Dormant,
            "awake" => Self::Awake,
            _ => return None,
        })
    }
}

/// `CreakingHeartBlock.STATE` / `AXIS` / `NATURAL` property keys
/// (`CreakingHeartBlock`).
pub const STATE: &str = "creaking_heart_state";
pub const AXIS: &str = "axis";
pub const NATURAL: &str = "natural";

/// `CreakingHeartBlockEntity`'s persisted + runtime state.
#[derive(Clone, Debug, Default)]
pub struct CreakingHeart {
    /// `creakingInfo` — vanilla's `Either<Creaking, UUID>` collapses
    /// to the stored UUID (both arms persist the same id).
    pub creaking: Option<Uuid>,
    /// `ticksExisted` — the 30-tick resolution grace counter.
    pub ticks_existed: i64,
    /// `ticker` — the `updateCreakingState` cadence.
    pub ticker: i32,
    /// `emitter` — the hurt-call countdown.
    pub emitter: i32,
    /// `emitterTarget`.
    pub emitter_target: Option<Vec3>,
    /// `outputSignal`.
    pub output_signal: i32,
}

impl CreakingHeart {
    /// `loadAdditional` (`CreakingHeartBlockEntity`): a UUID calls
    /// `setCreakingInfo` and resets the grace counter; absence clears the protector.
    /// Ticker, emitter and output state are not read from NBT.
    pub fn load(&mut self, tag: &Compound) {
        if let Some(uuid) = tag.get("creaking").and_then(uuid_from_tag) {
            self.set_creaking_uuid(uuid, true);
        } else {
            self.clear_creaking();
        }
    }

    /// `saveAdditional`.
    pub fn store(&self, tag: &mut Compound) {
        if let Some(uuid) = self.creaking {
            tag.insert("creaking", uuid_to_tag(uuid));
        } else {
            tag.remove("creaking");
        }
    }

    /// `setCreakingInfo(Creaking)` / `setCreakingInfo(UUID)`
    ///  — the UUID arm resets `ticksExisted`.
    pub fn set_creaking_uuid(&mut self, uuid: Uuid, reset_grace: bool) {
        self.creaking = Some(uuid);
        if reset_grace {
            self.ticks_existed = 0;
        }
    }

    /// `clearCreakingInfo`.
    pub fn clear_creaking(&mut self) {
        self.creaking = None;
    }

    /// `distanceToCreaking`: `distanceToSqr(Vec3.atBottomCenterOf
    /// (pos))` of the protector's centre.
    pub fn distance_to_creaking(&self, pos: BlockPos, protector: Vec3) -> f64 {
        let heart = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
        let dx = protector.x - heart.x;
        let dy = protector.y - heart.y;
        let dz = protector.z - heart.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }

    /// `computeAnalogOutputSignal`: 15 at the heart, 1 at the
    /// 32-block edge, 0 without a live protector.
    pub fn compute_analog_output_signal(&self, pos: BlockPos, protector: Option<Vec3>) -> i32 {
        if self.creaking.is_none() {
            return 0;
        }
        let Some(p) = protector else { return 0 };
        let distance = self.distance_to_creaking(pos, p);
        let scaled = distance.clamp(0.0, CREAKING_ROAMING_RADIUS as f64)
            / CREAKING_ROAMING_RADIUS as f64;
        15 - (scaled * 15.0).floor() as i32
    }
}

// ---------------------------------------------------------------------------
// Block-state machine
// ---------------------------------------------------------------------------

/// `CreakingHeartBlock.hasRequiredLogs`: both cells along the
/// axis must be `#minecraft:pale_oak_logs` carrying the same axis.
pub fn has_required_logs(
    server: &impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
) -> bool {
    let axis = blocks::prop(state, AXIS).unwrap_or("y");
    for d in axis_directions(axis) {
        let (dx, dy, dz) = dir::step(d);
        let np = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let ns = server.get_block(np);
        if !ns.block().is_in_tag("minecraft:pale_oak_logs") {
            return false;
        }
        if blocks::prop(ns, AXIS) != Some(axis) {
            return false;
        }
    }
    true
}

/// `Direction.Axis.getDirections()` for the pillar axis.
fn axis_directions(axis: &str) -> [u8; 2] {
    match axis {
        "x" => [dir::EAST, dir::WEST],
        "z" => [dir::SOUTH, dir::NORTH],
        _ => [dir::UP, dir::DOWN],
    }
}

/// The block-state `STATE` value (`CreakingHeartBlock.STATE`).
pub fn state_of(state: BlockState) -> CreakingHeartState {
    blocks::prop(state, STATE)
        .and_then(CreakingHeartState::from_name)
        .unwrap_or(CreakingHeartState::Uprooted)
}

/// `CreakingHeartBlock.updateState`: an UPROOTED heart with logs
/// on both ends wakes (or sleeps) per `CREAKING_ACTIVE`; otherwise it stays
/// where it is.
pub fn update_state(
    server: &impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    creaking_active: bool,
) -> BlockState {
    let has_logs = has_required_logs(server, pos, state);
    let disabled = state_of(state) == CreakingHeartState::Uprooted;
    if has_logs && disabled {
        let next = if creaking_active {
            CreakingHeartState::Awake
        } else {
            CreakingHeartState::Dormant
        };
        blocks::set(state, STATE, next.name())
    } else {
        state
    }
}

/// `CreakingHeartBlockEntity.updateCreakingState`: without logs
/// and without a linked protector the heart is UPROOTED; with logs it is
/// AWAKE during the creaking-night window and DORMANT otherwise.
pub fn update_creaking_state(
    server: &impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    has_protector: bool,
    creaking_active: bool,
) -> BlockState {
    if !has_required_logs(server, pos, state) && !has_protector {
        return blocks::set(state, STATE, CreakingHeartState::Uprooted.name());
    }
    let next = if creaking_active {
        CreakingHeartState::Awake
    } else {
        CreakingHeartState::Dormant
    };
    blocks::set(state, STATE, next.name())
}

/// `EnvironmentAttributes.CREAKING_ACTIVE` on the overworld day timeline
/// (`data/minecraft/timeline/day.json:146`: true at 12600, false at 23401 —
/// the same track the eyeblossom reads): awake for ticks 12600..=23400.
pub fn creaking_active_at(time_of_day: i64) -> bool {
    crate::environment::day_bool("gameplay/creaking_active", time_of_day, false)
}

// ---------------------------------------------------------------------------
// Resin spread
// ---------------------------------------------------------------------------

/// `CreakingHeartBlockEntity.spreadResin`: a breadth-first walk
/// of at most `MAX_COUNT` cells around the heart, expanding `MAX_DEPTH`
/// levels; the first `#minecraft:pale_oak_logs` cell whose shuffle-ordered
/// neighbour can hold resin is claimed.
///
/// Vanilla calls this per clump from `creakingHurt`; the caller plays
/// `block.resin.place` and fires `BLOCK_PLACE` for every returned position.
pub fn spread_resin(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    random: &mut mc_random::LegacyRandomSource,
) -> Option<BlockPos> {
    // `BlockPos.breadthFirstTraversal(pos, 2, 64, visitor, node)`: a FIFO
    // queue, the visitor collecting every log neighbour of each visited
    // cell, and the node consumer claiming the first placement it can make.
    // The port visits in the same order and returns at the first claim.
    let mut queue: std::collections::VecDeque<(BlockPos, i32)> = Default::default();
    queue.push_back((pos, 0));
    let mut visited = 0;
    while let Some((p, depth)) = queue.pop_front() {
        visited += 1;
        if visited > MAX_COUNT {
            break;
        }
        if depth < MAX_DEPTH {
            for d in shuffled_dirs(random) {
                let (dx, dy, dz) = dir::step(d);
                queue.push_back((BlockPos::new(p.x + dx, p.y + dy, p.z + dz), depth + 1));
            }
        }
        if !server.get_block(p).block().is_in_tag("minecraft:pale_oak_logs") {
            continue;
        }
        for d in shuffled_dirs(random) {
            let (dx, dy, dz) = dir::step(d);
            let np = BlockPos::new(p.x + dx, p.y + dy, p.z + dz);
            let neighbour = server.get_block(np);
            let opposite = dir::opposite(d);
            let next = if neighbour.is_air() {
                Some(resin_clump_state(opposite, false))
            } else if neighbour.block().name() == "minecraft:water"
                && neighbour.physics().has_fluid
            {
                // `neighbourState.getFluidState().isSource()` — a water
                // source block; the port's water states carry `level=0`.
                if blocks::prop(neighbour, "level").is_none_or(|l| l == "0") {
                    Some(resin_clump_state(opposite, true))
                } else {
                    None
                }
            } else if neighbour.block().name() == "minecraft:resin_clump" {
                if crate::multiface::has_face(neighbour, opposite) {
                    None
                } else {
                    Some(crate::multiface::add_face(neighbour, opposite))
                }
            } else {
                None
            };
            if let Some(state) = next {
                server.set_block(np, state, crate::update::flags::UPDATE_ALL);
                return Some(np);
            }
        }
    }
    None
}

/// `Blocks.RESIN_CLUMP.defaultBlockState().setValue(MultifaceBlock.WATERLOGGED, …)`
/// with the face toward the log set.
fn resin_clump_state(face: u8, waterlogged: bool) -> BlockState {
    let base = Block::from_name("minecraft:resin_clump")
        .expect("resin_clump is in the block registry")
        .default_state();
    let base = blocks::set(base, "waterlogged", if waterlogged { "true" } else { "false" });
    crate::multiface::add_face(base, face)
}

/// `Util.shuffledCopy(Direction.values(), random)` (`Util`):
/// the six directions Fisher-Yates shuffled off the level RNG.
fn shuffled_dirs(random: &mut mc_random::LegacyRandomSource) -> [u8; 6] {
    let mut dirs = dir::ALL;
    for i in (1..dirs.len()).rev() {
        let j = random.next_int_bound(i as i32 + 1) as usize;
        dirs.swap(i, j);
    }
    dirs
}

// ---------------------------------------------------------------------------
// UUID NBT (`UUIDUtil.CODEC` = int_array(4))
// ---------------------------------------------------------------------------

fn uuid_to_tag(uuid: Uuid) -> Tag {
    let (a, b) = uuid.as_u64_pair();
    Tag::IntArray(vec![
        (a >> 32) as i32,
        a as u32 as i32,
        (b >> 32) as i32,
        b as u32 as i32,
    ])
}

fn uuid_from_tag(tag: &Tag) -> Option<Uuid> {
    let Tag::IntArray(v) = tag else { return None };
    if v.len() != 4 {
        return None;
    }
    let a = ((v[0] as u32 as u64) << 32) | v[1] as u32 as u64;
    let b = ((v[2] as u32 as u64) << 32) | v[3] as u32 as u64;
    Some(Uuid::from_u64_pair(a, b))
}

// ---------------------------------------------------------------------------
// World registry (the vault convention)
// ---------------------------------------------------------------------------

impl World {
    /// `sync_be_lists` arm for `minecraft:creaking_heart`: a freshly placed
    /// heart gets its entry, loaded from the chunk NBT when present.
    pub fn ensure_creaking_heart(&mut self, pos: BlockPos) {
        if self.creaking_hearts.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let mut heart = CreakingHeart::default();
        if let Some(nbt) = self.block_entity(pos) {
            heart.load(nbt);
        }
        self.creaking_hearts.push((pos, heart));
    }

    /// Discard the old BE (`LevelChunk`).
    pub fn remove_creaking_heart(&mut self, pos: BlockPos) {
        self.creaking_hearts.retain(|(p, _)| *p != pos);
    }

    /// `LevelChunk` load: every stored `minecraft:creaking_heart` BE gets
    /// its list entry (the vault convention).
    pub fn register_creaking_hearts_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id") == Some("minecraft:creaking_heart"))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.creaking_hearts.iter().any(|(q, _)| *q == p) {
                continue;
            }
            let mut heart = CreakingHeart::default();
            heart.load(&tag);
            self.creaking_hearts.push((p, heart));
        }
    }

    /// Persist + drop the hearts whose chunk is about to unload.
    pub fn unload_creaking_hearts_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, CreakingHeart)> = self
            .creaking_hearts
            .iter()
            .filter(|(p, _)| crate::creaking_heart::chunk_of(*p) == chunk)
            .map(|(p, h)| (*p, h.clone()))
            .collect();
        for (p, h) in &going {
            self.persist_creaking_heart(*p, h);
        }
        self.creaking_hearts
            .retain(|(p, _)| crate::creaking_heart::chunk_of(*p) != chunk);
    }

    pub fn creaking_heart(&self, pos: BlockPos) -> Option<&CreakingHeart> {
        self.creaking_hearts
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, h)| h)
    }

    pub fn creaking_heart_mut(&mut self, pos: BlockPos) -> Option<&mut CreakingHeart> {
        self.creaking_hearts
            .iter_mut()
            .find(|(p, _)| *p == pos)
            .map(|(_, h)| h)
    }

    /// Write the heart's persisted field into its stored BE compound
    /// (`BlockEntity.saveWithoutMetadata` for the `creaking` key).
    pub fn persist_creaking_heart(&mut self, pos: BlockPos, heart: &CreakingHeart) {
        let mut nbt = self.block_entity(pos).cloned().unwrap_or_else(|| {
            let mut c = Compound::new();
            c.put_str("id", "minecraft:creaking_heart");
            c.put_int("x", pos.x);
            c.put_int("y", pos.y);
            c.put_int("z", pos.z);
            c
        });
        heart.store(&mut nbt);
        self.set_block_entity(pos, nbt);
    }
}

/// The chunk a heart belongs to (`ChunkPos.containing`).
pub fn chunk_of(pos: BlockPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 4, pos.z >> 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_names_and_the_night_window() {
        for (name, state) in [
            ("uprooted", CreakingHeartState::Uprooted),
            ("dormant", CreakingHeartState::Dormant),
            ("awake", CreakingHeartState::Awake),
        ] {
            assert_eq!(CreakingHeartState::from_name(name), Some(state));
            assert_eq!(state.name(), name);
        }
        assert_eq!(CreakingHeartState::from_name("spawning"), None);
        // `Timelines`: true at 12600, false at 23401.
        assert!(!creaking_active_at(12599));
        assert!(creaking_active_at(12600));
        assert!(creaking_active_at(23400));
        assert!(!creaking_active_at(23401));
        assert!(creaking_active_at(24000 + 20000));
    }

    #[test]
    fn analog_output_scales_with_distance() {
        let mut h = CreakingHeart::default();
        let pos = BlockPos::new(0, 64, 0);
        // No protector → 0.
        assert_eq!(h.compute_analog_output_signal(pos, None), 0);
        h.set_creaking_uuid(Uuid::from_u128(7), true);
        // At the heart's bottom centre → 15.
        assert_eq!(
            h.compute_analog_output_signal(pos, Some(Vec3::new(0.5, 64.0, 0.5))),
            15
        );
        // Halfway out → 15 - floor(0.5 * 15) = 8.
        assert_eq!(
            h.compute_analog_output_signal(pos, Some(Vec3::new(0.5 + 16.0, 64.0, 0.5))),
            8
        );
        // Past 32 blocks → clamped to 0 → 15 - 15 = 0.
        assert_eq!(
            h.compute_analog_output_signal(pos, Some(Vec3::new(0.5 + 40.0, 64.0, 0.5))),
            0
        );
    }

    #[test]
    fn creaking_uuid_round_trips_through_nbt() {
        let mut h = CreakingHeart::default();
        h.set_creaking_uuid(Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788), true);
        let mut tag = Compound::new();
        h.store(&mut tag);
        let mut back = CreakingHeart::default();
        back.load(&tag);
        assert_eq!(back.creaking, h.creaking);
        // A heart without a link writes nothing (and drops a stale key).
        tag.put_str("creaking", "stale");
        back.clear_creaking();
        back.store(&mut tag);
        assert!(tag.get("creaking").is_none());
    }
}
