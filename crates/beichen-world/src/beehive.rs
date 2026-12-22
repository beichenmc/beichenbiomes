//! Beehive block entity — port of
//! `BeehiveBlockEntity` (26.2),
//! shared by `minecraft:beehive` and `minecraft:bee_nest`.
//!
//! Persistence uses the chunk's stored BE compound (`bees` occupant list +
//! `flower_pos`) — the same shape chests/brewing stands use. Runtime state
//! lives in [`World::beehives`], the per-level BE list. The entity release
//! half (spawn the bee, anger, honey delivery) is host-side
//! (`beichen-server`'s `gameplay::beehive`) because it spawns entities;
//! this module owns the stored state, the occupant timers, the smoke/fire
//! predicates and the release math.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};

use crate::access::LevelAccess;
use crate::state::World;

/// `BeehiveBlockEntity.MAX_OCCUPANTS` (`BeehiveBlockEntity`).
pub const MAX_OCCUPANTS: usize = 3;
/// `BeehiveBlockEntity.MIN_TICKS_BEFORE_REENTERING_HIVE` — the
/// `Bee.stayOutOfHiveCountdown` after leaving (`Bee`).
pub const MIN_TICKS_BEFORE_REENTERING: i32 = 400;
/// `BeehiveBlockEntity.MIN_OCCUPATION_TICKS_NECTAR`.
pub const MIN_OCCUPATION_TICKS_NECTAR: i32 = 2400;
/// `BeehiveBlockEntity.MIN_OCCUPATION_TICKS_NECTARLESS`.
pub const MIN_OCCUPATION_TICKS_NECTARLESS: i32 = 600;

/// `BeehiveBlockEntity.BeeReleaseStatus` (`BeehiveBlockEntity`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReleaseStatus {
    /// `HONEY_DELIVERED` — the bee drops its nectar and the hive gains a
    /// honey level (`releaseOccupant`).
    HoneyDelivered,
    /// `BEE_RELEASED`.
    BeeReleased,
    /// `EMERGENCY` — ignores the front-blocked gate
    /// (`releaseOccupant`).
    Emergency,
}

/// `BeehiveBlockEntity.Occupant` — the stored bee: its entity
/// NBT (`entityData`, saved with `Occupant.of`) plus the hive timers.
#[derive(Clone, Debug)]
pub struct Occupant {
    /// `Occupant.entityData` — the bee's full entity NBT (the `id` key is
    /// kept, matching vanilla's `TypedEntityData` compound).
    pub entity_nbt: Compound,
    /// `Occupant.ticksInHive`.
    pub ticks_in_hive: i32,
    /// `Occupant.minTicksInHive`.
    pub min_ticks_in_hive: i32,
}

impl Occupant {
    /// `BeeData.hasNectar`: `entityData.getUnsafe()
    /// .getBooleanOr("HasNectar", false)`.
    pub fn has_nectar(&self) -> bool {
        self.entity_nbt.get_byte("HasNectar").unwrap_or(0) != 0
    }
}

/// `BeehiveBlockEntity.BeeData` — an occupant plus its live
/// `ticksInHive` counter.
#[derive(Clone, Debug)]
pub struct BeeData {
    pub occupant: Occupant,
    /// `BeeData.ticksInHive` (starts at `occupant.ticksInHive`).
    pub ticks_in_hive: i32,
}

impl BeeData {
    pub fn new(occupant: Occupant) -> Self {
        let ticks_in_hive = occupant.ticks_in_hive;
        Self { occupant, ticks_in_hive }
    }

    /// `BeeData.tick()`: `return this.ticksInHive++ >
    /// this.occupant.minTicksInHive;` — due when the pre-increment count
    /// has passed the minimum.
    pub fn tick(&mut self) -> bool {
        let due = self.ticks_in_hive > self.occupant.min_ticks_in_hive;
        self.ticks_in_hive += 1;
        due
    }

    /// `BeeData.toOccupant()` — the release snapshot.
    pub fn to_occupant(&self) -> Occupant {
        Occupant {
            entity_nbt: self.occupant.entity_nbt.clone(),
            ticks_in_hive: self.ticks_in_hive,
            min_ticks_in_hive: self.occupant.min_ticks_in_hive,
        }
    }

    /// `BeeData.hasNectar`.
    pub fn has_nectar(&self) -> bool {
        self.occupant.has_nectar()
    }
}

/// `BeehiveBlockEntity` runtime state (`stored`, `savedFlowerPos`).
#[derive(Clone, Debug, Default)]
pub struct Beehive {
    /// `BeehiveBlockEntity.stored`.
    pub stored: Vec<BeeData>,
    /// `BeehiveBlockEntity.savedFlowerPos`.
    pub saved_flower_pos: Option<BlockPos>,
}

impl Beehive {
    pub fn empty() -> Self {
        Self::default()
    }

    /// `loadAdditional`: the `bees` list + `flower_pos`.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut stored = Vec::new();
        if let Some(Tag::List(List(bees))) = tag.get("bees") {
            for entry in bees {
                let Some(entity_nbt) = entry.as_compound().and_then(|c| c.get_compound("entity_data")).cloned() else {
                    continue;
                };
                let ticks = entry.as_compound().and_then(|c| c.get_int("ticks_in_hive")).unwrap_or(0);
                let min = entry
                    .as_compound()
                    .and_then(|c| c.get_int("min_ticks_in_hive"))
                    .unwrap_or(MIN_OCCUPATION_TICKS_NECTARLESS);
                stored.push(BeeData::new(Occupant {
                    entity_nbt,
                    ticks_in_hive: ticks,
                    min_ticks_in_hive: min,
                }));
            }
        }
        let saved_flower_pos = match tag.get("flower_pos") {
            Some(Tag::IntArray(v)) if v.len() == 3 => Some(BlockPos::new(v[0], v[1], v[2])),
            _ => None,
        };
        Self { stored, saved_flower_pos }
    }

    /// `saveAdditional`.
    pub fn to_nbt(&self) -> (List, Option<Tag>) {
        let bees: Vec<Tag> = self
            .stored
            .iter()
            .map(|d| {
                let mut entry = Compound::new();
                entry.insert("entity_data", Tag::Compound(d.occupant.entity_nbt.clone()));
                entry.insert("ticks_in_hive", Tag::Int(d.ticks_in_hive));
                entry.insert("min_ticks_in_hive", Tag::Int(d.occupant.min_ticks_in_hive));
                Tag::Compound(entry)
            })
            .collect();
        let flower = self.saved_flower_pos.map(|p| Tag::IntArray(vec![p.x, p.y, p.z]));
        (List(bees), flower)
    }

    /// `BeehiveBlockEntity.isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.stored.is_empty()
    }

    /// `BeehiveBlockEntity.isFull`.
    pub fn is_full(&self) -> bool {
        self.stored.len() == MAX_OCCUPANTS
    }

    /// `BeehiveBlockEntity.getOccupantCount`.
    pub fn occupant_count(&self) -> usize {
        self.stored.len()
    }

    /// `BeehiveBlockEntity.storeBee`.
    pub fn store_bee(&mut self, occupant: Occupant) {
        self.stored.push(BeeData::new(occupant));
    }

    /// `releaseAllOccupants` shape: drain every stored
    /// occupant as a release candidate. The host releases each and keeps
    /// the ones that could not spawn (its `removeIf` mirrors the release
    /// predicate).
    pub fn take_all(&mut self) -> Vec<Occupant> {
        std::mem::take(&mut self.stored).into_iter().map(|d| d.to_occupant()).collect()
    }
}

/// `CampfireBlock.isLitCampfire` (`CampfireBlock`): has the
/// `lit` property, in `minecraft:campfires`, and lit.
pub fn is_lit_campfire(state: BlockState) -> bool {
    state.property("lit").is_some()
        && state.block().is_in_tag("minecraft:campfires")
        && state.property("lit") == Some("true")
}

/// `CampfireBlock.isSmokeyPos` (`CampfireBlock`): walk up to
/// 5 cells below; a lit campfire smokes, and a cell that blocks the 4px
/// `SHAPE_VIRTUAL_POST` column ends the walk — its own below cell may
/// still be the campfire (the smoke post stops at the first obstruction).
pub fn is_smokey_pos(server: &impl LevelAccess, pos: BlockPos) -> bool {
    for i in 1..=5i32 {
        let at = BlockPos::new(pos.x, pos.y - i, pos.z);
        let state = server.get_block(at);
        if is_lit_campfire(state) {
            return true;
        }
        if smoke_blocked(state) {
            let below = BlockPos::new(at.x, at.y - 1, at.z);
            return is_lit_campfire(server.get_block(below));
        }
    }
    false
}

/// `Shapes.joinIsNotEmpty(SHAPE_VIRTUAL_POST, collisionShape, AND)` over
/// the 4px centre column (`CampfireBlock`) — any collision AABB
/// covering the cell centre within 2px horizontally.
fn smoke_blocked(state: BlockState) -> bool {
    state.collision_shape().iter().any(|b| {
        b.max_x > 0.375 && b.min_x < 0.625 && b.max_z > 0.375 && b.min_z < 0.625
    })
}

/// `BeehiveBlockEntity.isFireNearby` (`BeehiveBlockEntity`): any `FireBlock` in the
/// 3x3x3 around the hive.
pub fn is_fire_nearby(server: &impl LevelAccess, pos: BlockPos) -> bool {
    is_fire_nearby_with(|at| server.get_block(at), pos)
}

/// [`is_fire_nearby`] over any block getter, so the bee's goal view (`MobWorld`) answers the same.
pub fn is_fire_nearby_with(block_at: impl Fn(BlockPos) -> BlockState, pos: BlockPos) -> bool {
    for dx in -1i32..=1 {
        for dy in -1i32..=1 {
            for dz in -1i32..=1 {
                let name = block_at(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)).block().name();
                if name == "minecraft:fire" || name == "minecraft:soul_fire" {
                    return true;
                }
            }
        }
    }
    false
}

/// `BeehiveBlockEntity.releaseOccupant` front gate: the cell
/// in front of the hive (`BeehiveBlock.FACING`) must have an empty
/// collision shape unless the release is `EMERGENCY`.
pub fn front_blocked(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let facing = crate::blocks::prop(state, "facing")
        .and_then(crate::blocks::dir::from_name)
        .unwrap_or(crate::blocks::dir::NORTH);
    let front = crate::blocks::connect::offset(pos, facing);
    !crate::blocks::support_shape(server, front, server.get_block(front)).is_empty()
}

/// `releaseOccupant` spawn placement: the bee snaps to the
/// centre plus `0.55 + bbWidth / 2` along `FACING` (or the centre when the
/// front is blocked), at `y + 0.5 - bbHeight / 2`.
pub fn release_position(
    pos: BlockPos,
    state: BlockState,
    front_blocked: bool,
    bb_width: f64,
    bb_height: f64,
) -> (f64, f64, f64) {
    let facing = crate::blocks::prop(state, "facing")
        .and_then(crate::blocks::dir::from_name)
        .unwrap_or(crate::blocks::dir::NORTH);
    let (fx, _, fz) = crate::blocks::dir::step(facing);
    let delta = if front_blocked { 0.0 } else { 0.55 + bb_width / 2.0 };
    (
        pos.x as f64 + 0.5 + delta * fx as f64,
        pos.y as f64 + 0.5 - bb_height / 2.0,
        pos.z as f64 + 0.5 + delta * fz as f64,
    )
}

/// `BeehiveBlock.getHoneyLevel` (`BeehiveBlockEntity`).
pub fn honey_level(state: BlockState) -> i32 {
    crate::blocks::prop(state, "honey_level").and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// `releaseOccupant`'s `HONEY_DELIVERED` honey bump: one
/// level, or two on a 1/100 roll, capped at 5 (`BeehiveBlock.MAX_HONEY_LEVELS`).
/// `roll` is `random.nextInt(100) == 0`. Returns the next state.
pub fn honey_bump(state: BlockState, roll: i32) -> BlockState {
    let level = honey_level(state);
    if level >= 5 {
        return state;
    }
    let mut increase = if roll == 0 { 2 } else { 1 };
    if level + increase > 5 {
        increase -= 1;
    }
    crate::blocks::set(state, "honey_level", &(level + increase).to_string())
}

/// `BeehiveBlock.resetHoneyLevel` (`BeehiveBlock`).
pub fn reset_honey_level(state: BlockState) -> BlockState {
    crate::blocks::set(state, "honey_level", "0")
}

/// Write the `bees` list + `flower_pos` into the chunk BE compound
/// (`saveAdditional`, `BeehiveBlockEntity`).
pub fn persist(world: &mut World, pos: BlockPos, h: &Beehive, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    let (bees, flower) = h.to_nbt();
    tag.insert("bees", Tag::List(bees));
    match flower {
        Some(t) => {
            tag.insert("flower_pos", t);
        }
        None => {
            tag.remove("flower_pos");
        }
    }
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the hive BE at `pos` if missing, loading from NBT.
    pub fn ensure_beehive(&mut self, pos: BlockPos) {
        if self.beehives.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let h = self.block_entity(pos).map(Beehive::from_nbt).unwrap_or_else(Beehive::empty);
        self.beehives.push((pos, h));
    }

    pub fn remove_beehive(&mut self, pos: BlockPos) {
        self.beehives.retain(|(p, _)| *p != pos);
    }

    pub fn beehive(&self, pos: BlockPos) -> Option<&Beehive> {
        self.beehives.iter().find(|(p, _)| *p == pos).map(|(_, h)| h)
    }

    pub fn beehive_mut(&mut self, pos: BlockPos) -> Option<&mut Beehive> {
        self.beehives.iter_mut().find(|(p, _)| *p == pos).map(|(_, h)| h)
    }

    /// Scan a freshly loaded chunk for hive BEs.
    pub fn register_beehives_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(id, "minecraft:beehive" | "minecraft:bee_nest" | "beehive" | "bee_nest")
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.beehives.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.beehives.push((p, Beehive::from_nbt(&tag)));
        }
    }

    /// Persist + drop hive BEs whose chunk is about to unload.
    pub fn unload_beehives_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, Beehive, String)> = self
            .beehives
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, h)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, h.clone(), id)
            })
            .collect();
        for (p, h, id) in &going {
            persist(self, *p, h, id);
        }
        self.beehives.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}
