//! `BaseSpawner` + `SpawnerBlockEntity`
//! the mob-spawner block entity: stored state, NBT round-trip and the
//! per-level ticking list.
//!
//! The spawn driver lives in `beichen_server::gameplay::spawner` (it needs
//! the live entity store, spawn-rule helpers and packet fanout — the same
//! split as `furnace.rs`/`gameplay::furnace.rs`); this module is the
//! `SpawnerBlockEntity` persistence half plus the pure-data pieces
//! (`delay`, `getOrCreateNextSpawnData`, `setEntityId`).
//!
//! Vanilla anchors:
//! - field set + NBT keys: `BaseSpawner`, `.load`/`.save`
//! - `SpawnData`: — `{entity: {...},
//!   custom_spawn_rules: {block_light_limit, sky_light_limit},...}`
//! - `SpawnPotentials`: `WeightedList<SpawnData>` — NBT entries are
//!   `{data: <spawnData>, weight: <int>}` (`SpawnData.LIST_CODEC`).

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_random::{LegacyRandomSource, RandomSource};

/// `RandomSource.nextInt/nextIntBound` subset every spawner draw needs
/// (`BaseSpawner` draws off `level.getRandom()` = the level's legacy
/// `Level.random` stream). Implemented for the `mc_random` RNG types the
/// world and server hold.
pub trait SpawnerRng {
    fn next_int_bound(&mut self, bound: i32) -> i32;
}

impl SpawnerRng for RandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        RandomSource::next_int_bound(self, bound)
    }
}

impl SpawnerRng for LegacyRandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        LegacyRandomSource::next_int_bound(self, bound)
    }
}

use crate::state::World;

/// `SpawnData.CustomSpawnRules` ( `custom_spawn_rules`):
/// inclusive light ranges `[min, max]` per layer (`InclusiveRange<Integer>`
/// encodes as an IntArray `[lo, hi]`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CustomSpawnRules {
    /// `block_light_limit` (`level.getBrightness(LightLayer.BLOCK, pos)`).
    pub block_light: Option<(i32, i32)>,
    /// `sky_light_limit` (`level.getEffectiveSkyBrightness(pos)` = `skyLight - skyDarken`).
    pub sky_light: Option<(i32, i32)>,
}

/// One `InclusiveRange<Integer>` — `[min, max]` IntArray on the wire
/// (`SpawnData.LightBoundaries` codec).
fn read_inclusive_range(tag: Option<&Tag>) -> Option<(i32, i32)> {
    let tag = tag?;
    match tag {
        Tag::IntArray(a) if a.len() >= 2 => Some((a[0], a[1])),
        _ => {
            let l = tag.as_list()?;
            let lo = match l.get(0) {
                Some(Tag::Int(v)) => *v,
                Some(Tag::Short(v)) => *v as i32,
                _ => return None,
            };
            let hi = match l.get(1) {
                Some(Tag::Int(v)) => *v,
                Some(Tag::Short(v)) => *v as i32,
                _ => return None,
            };
            Some((lo, hi))
        }
    }
}

impl CustomSpawnRules {
    /// `SpawnData.getCustomSpawnRules` — absent/empty compound → `None`.
    pub fn read(entity_tag_parent: &Compound) -> Option<Self> {
        let rules = entity_tag_parent.get_compound("custom_spawn_rules")?;
        let block_light = read_inclusive_range(rules.get("block_light_limit"));
        let sky_light = read_inclusive_range(rules.get("sky_light_limit"));
        if block_light.is_none() && sky_light.is_none() {
            return None;
        }
        Some(Self { block_light, sky_light })
    }

    /// `CustomSpawnRules.isValidPosition`.
    #[inline]
    pub fn is_valid_position(&self, block_light: i32, effective_sky: i32) -> bool {
        self.block_light
            .map(|(lo, hi)| lo <= block_light && block_light <= hi)
            .unwrap_or(true)
            && self
                .sky_light
                .map(|(lo, hi)| lo <= effective_sky && effective_sky <= hi)
                .unwrap_or(true)
    }
}

/// `SpawnData` — the entity compound stays raw NBT: the
/// spawner hands it to `EntityType.loadEntityRecursive` verbatim, so
/// unknown keys must pass through untouched.
#[derive(Clone, Debug, Default)]
pub struct SpawnData {
    /// `entityToSpawn` — the full `entity` compound (`SpawnData.ENTITY_TAG`).
    pub entity: Compound,
    /// `customSpawnRules` — `None` when the key is absent.
    pub rules: Option<CustomSpawnRules>,
    /// Every key besides `entity`/`custom_spawn_rules`, preserved verbatim
    /// for the save round-trip (e.g. trial-spawner `equipment`).
    pub extra: Compound,
}

impl SpawnData {
    /// `SpawnData.CODEC` decode of `{entity, custom_spawn_rules?, ...}`.
    pub fn read(tag: &Compound) -> Self {
        let entity = tag.get_compound("entity").cloned().unwrap_or_default();
        let rules = CustomSpawnRules::read(tag);
        let mut extra = Compound::new();
        for (k, v) in tag.iter() {
            if k != "entity" && k != "custom_spawn_rules" {
                extra.insert(k, v.clone());
            }
        }
        Self { entity, rules, extra }
    }

    /// `SpawnData.CODEC` encode — `{<extra>, custom_spawn_rules?, entity}`.
    pub fn write(&self) -> Compound {
        let mut out = self.extra.clone();
        if let Some(rules) = &self.rules {
            let mut c = Compound::new();
            if let Some(r) = rules.block_light {
                c.insert("block_light_limit", Tag::IntArray(vec![r.0, r.1]));
            }
            if let Some(r) = rules.sky_light {
                c.insert("sky_light_limit", Tag::IntArray(vec![r.0, r.1]));
            }
            out.insert("custom_spawn_rules", Tag::Compound(c));
        }
        out.insert("entity", Tag::Compound(self.entity.clone()));
        out
    }

    /// `SpawnData.getEntityToSpawn` — `entity.id` when present.
    #[inline]
    pub fn entity_id(&self) -> Option<&str> {
        self.entity.get_str("id")
    }

    /// `BaseSpawner` — `getEntityToSpawn().putString("id", type)`.
    pub fn set_entity_id(&mut self, type_name: &str) {
        self.entity.put_str("id", type_name);
    }

    /// `TypedEntityData.loadInto(SpawnData, registry)`
    /// write the type's id, then merge the
    /// component's tag over it — what a creative op's `entity_data` spawn egg
    /// does.
    pub fn set_entity_data(&mut self, type_name: &str, tag: &Compound) {
        self.entity.put_str("id", type_name);
        for (k, v) in tag.iter() {
            self.entity.insert(k.to_string(), v.clone());
        }
    }

    /// `nextSpawnData.getEntityToSpawn().size() == 1 && getString("id")`
    /// the `hasNoConfiguration` test that gates `finalizeSpawn`
    pub fn has_no_configuration(&self) -> bool {
        self.entity.iter().count() == 1 && self.entity.get_str("id").is_some()
    }
}

/// One `SpawnPotentials` entry — `{data: <SpawnData>, weight: <int>}`.
#[derive(Clone, Debug)]
pub struct SpawnPotential {
    pub data: SpawnData,
    pub weight: i32,
}

/// `BaseSpawner` — the plain-data half of `SpawnerBlockEntity.spawner`.
#[derive(Clone, Debug)]
pub struct Spawner {
    /// `spawnDelay`: `-1` while the spawner waits for
    /// a player in range, `>0` counting down, `0` = attempt this tick.
    pub spawn_delay: i16,
    /// `spawnPotentials`.
    pub potentials: Vec<SpawnPotential>,
    /// `nextSpawnData`.
    pub next_spawn_data: Option<SpawnData>,
    /// The `potentials` index `next_spawn_data` was drawn from — vanilla's
    /// `WeightedList.getRandom` hands out the *stored* `SpawnData` instance,
    /// so a write through `nextSpawnData` (the spawn egg's `setEntityId`)
    /// also changes the potential the next `delay()` re-draws. Our draw
    /// clones, so the index keeps the alias explicit.
    pub next_spawn_index: Option<usize>,
    /// `spin`/`oSpin` — rotating display; only the
    /// clientTick copy spins, but the fields exist for parity.
    pub spin: f64,
    pub o_spin: f64,
    /// `BaseSpawner` (load defaults in `from_nbt`).
    pub min_spawn_delay: i16,
    pub max_spawn_delay: i16,
    pub spawn_count: i16,
    pub max_nearby_entities: i16,
    pub required_player_range: i16,
    pub spawn_range: i16,
}

impl Default for Spawner {
    /// `BaseSpawner` field initializers.
    fn default() -> Self {
        Self {
            spawn_delay: 20,
            potentials: Vec::new(),
            next_spawn_data: None,
            next_spawn_index: None,
            spin: 0.0,
            o_spin: 0.0,
            min_spawn_delay: 200,
            max_spawn_delay: 800,
            spawn_count: 4,
            max_nearby_entities: 6,
            required_player_range: 16,
            spawn_range: 4,
        }
    }
}

/// Vanilla `ValueInput` ops coerce numeric tags (`getShortOr("Delay")`,
/// `getIntOr("MinSpawnDelay")` read values `save` wrote as shorts
/// ,215-221`).
fn coerced_int(nbt: &Compound, key: &str) -> Option<i32> {
    match nbt.get(key)? {
        Tag::Byte(v) => Some(*v as i32),
        Tag::Short(v) => Some(*v as i32),
        Tag::Int(v) => Some(*v),
        Tag::Long(v) => Some(*v as i32),
        Tag::Float(v) => Some(*v as i32),
        Tag::Double(v) => Some(*v as i32),
        _ => None,
    }
}

impl Spawner {
    /// `BaseSpawner.load` over the stored BE
    /// compound (the `id`/`x`/`y`/`z` scaffold is ignored).
    pub fn from_nbt(nbt: &Compound) -> Self {
        let mut s = Spawner {
            spawn_delay: coerced_int(nbt, "Delay").unwrap_or(20) as i16,
            min_spawn_delay: coerced_int(nbt, "MinSpawnDelay").unwrap_or(200) as i16,
            max_spawn_delay: coerced_int(nbt, "MaxSpawnDelay").unwrap_or(800) as i16,
            spawn_count: coerced_int(nbt, "SpawnCount").unwrap_or(4) as i16,
            max_nearby_entities: coerced_int(nbt, "MaxNearbyEntities").unwrap_or(6) as i16,
            required_player_range: coerced_int(nbt, "RequiredPlayerRange").unwrap_or(16) as i16,
            spawn_range: coerced_int(nbt, "SpawnRange").unwrap_or(4) as i16,
            ..Default::default()
        };
        if let Some(Tag::Compound(sd)) = nbt.get("SpawnData") {
            s.next_spawn_data = Some(SpawnData::read(sd));
        }
        // `this.spawnPotentials = input.read("SpawnPotentials", LIST_CODEC).orElseGet(
        // WeightedList.of(nextSpawnData?: new SpawnData()))`:
        // of load): the fallback is for an ABSENT key only. A present empty list
        // stays empty, so the next delay roll consumes no RNG (`WeightedList.getRandom` on
        // an empty list) and the save writes `SpawnPotentials: []` again.
        let has_potentials = nbt.get_list("SpawnPotentials").is_some();
        if let Some(list) = nbt.get_list("SpawnPotentials") {
            for entry in list.iter() {
                if let Tag::Compound(e) = entry {
                    if let Some(Tag::Compound(data)) = e.get("data") {
                        s.potentials.push(SpawnPotential {
                            data: SpawnData::read(data),
                            weight: coerced_int(e, "weight").unwrap_or(1),
                        });
                    }
                }
            }
        }
        if !has_potentials {
            // `WeightedList.of(this.nextSpawnData!= null? this.nextSpawnData:
            // new SpawnData())` — the list entry IS
            // the `nextSpawnData` instance in vanilla, so keep the alias.
            s.potentials.push(SpawnPotential {
                data: s.next_spawn_data.clone().unwrap_or_default(),
                weight: 1,
            });
            if s.next_spawn_data.is_some() {
                s.next_spawn_index = Some(0);
            }
        }
        s
    }

    /// `BaseSpawner.save` — writes only the
    /// spawner keys (the `id`/`x`/`y`/`z` scaffold stays untouched).
    pub fn to_nbt(&self, nbt: &mut Compound) {
        nbt.put_short("Delay", self.spawn_delay);
        nbt.put_short("MinSpawnDelay", self.min_spawn_delay);
        nbt.put_short("MaxSpawnDelay", self.max_spawn_delay);
        nbt.put_short("SpawnCount", self.spawn_count);
        nbt.put_short("MaxNearbyEntities", self.max_nearby_entities);
        nbt.put_short("RequiredPlayerRange", self.required_player_range);
        nbt.put_short("SpawnRange", self.spawn_range);
        match &self.next_spawn_data {
            Some(sd) => {
                nbt.insert("SpawnData", Tag::Compound(sd.write()));
            }
            None => {
                nbt.remove("SpawnData");
            }
        }
        let mut list = List::new();
        for p in &self.potentials {
            let mut e = Compound::new();
            e.insert("data", Tag::Compound(p.data.write()));
            e.put_int("weight", p.weight);
            list.push(Tag::Compound(e));
        }
        nbt.insert("SpawnPotentials", Tag::List(list));
    }

    /// `SpawnerBlockEntity.getUpdateTag` (the
    /// `ClientboundBlockEntityDataPacket` payload is the full save minus
    /// `SpawnPotentials`).
    pub fn update_tag(&self, nbt: &mut Compound) {
        self.to_nbt(nbt);
        nbt.remove("SpawnPotentials");
    }

    /// `getOrCreateNextSpawnData`: the stored
    /// `nextSpawnData` when set, else one `WeightedList.getRandom` draw
    /// (empty list → fresh `SpawnData`, no RNG consumed — that empty-list
    /// path is what structure pieces rely on in `setEntityId`).
    pub fn get_or_create_next(&mut self, rng: &mut impl SpawnerRng) -> &mut SpawnData {
        if self.next_spawn_data.is_none() {
            match draw_potential_index(&self.potentials, rng) {
                Some(i) => {
                    self.next_spawn_data = Some(self.potentials[i].data.clone());
                    self.next_spawn_index = Some(i);
                }
                None => {
                    self.next_spawn_data = Some(SpawnData::default());
                    self.next_spawn_index = None;
                }
            }
        }
        self.next_spawn_data.as_mut().unwrap()
    }

    /// `BaseSpawner.setEntityId` — spawn-egg
    /// retarget (`SpawnEggItem.useOn` → `Spawner.setEntityId`). Vanilla's
    /// `getRandom` returns the stored list instance, so the write lands on
    /// the potential too; mirror that through [`Spawner::next_spawn_index`].
    pub fn set_entity_id(&mut self, type_name: &str, rng: &mut impl SpawnerRng) {
        self.get_or_create_next(rng).set_entity_id(type_name);
        if let Some(i) = self.next_spawn_index {
            if let Some(p) = self.potentials.get_mut(i) {
                p.data.set_entity_id(type_name);
            }
        }
    }

    /// `BaseSpawner.setEntityData` — the
    /// creative-op spawn egg: `getOrCreateNextSpawnData(level, random, pos)`
    /// then `TypedEntityData.loadInto(spawnData, registry)`, i.e. the id plus
    /// the component's tag, mirrored onto the potential like
    /// [`Spawner::set_entity_id`].
    pub fn set_entity_data(&mut self, type_name: &str, tag: &Compound, rng: &mut impl SpawnerRng) {
        self.get_or_create_next(rng).set_entity_data(type_name, tag);
        if let Some(i) = self.next_spawn_index {
            if let Some(p) = self.potentials.get_mut(i) {
                p.data.set_entity_data(type_name, tag);
            }
        }
    }

    /// `BaseSpawner.delay` — random `spawnDelay`
    /// in `[min, max)` then a fresh `SpawnData` pick from the potentials;
    /// `broadcastEvent(1)` is the caller's job (it needs packet access).
    pub fn delay(&mut self, rng: &mut impl SpawnerRng) {
        if self.max_spawn_delay <= self.min_spawn_delay {
            self.spawn_delay = self.min_spawn_delay;
        } else {
            self.spawn_delay = self.min_spawn_delay
                + rng.next_int_bound((self.max_spawn_delay - self.min_spawn_delay) as i32) as i16;
        }
        if let Some(i) = draw_potential_index(&self.potentials, rng) {
            self.next_spawn_data = Some(self.potentials[i].data.clone());
            self.next_spawn_index = Some(i);
        }
    }
}

/// `WeightedList.getRandom`: `nextInt(totalWeight)`
/// then walk the entries; the index of the drawn entry (`None` for an
/// empty/all-zero list).
fn draw_potential_index(
    potentials: &[SpawnPotential],
    rng: &mut impl SpawnerRng,
) -> Option<usize> {
    let total: i64 = potentials.iter().map(|p| p.weight.max(0) as i64).sum();
    if total <= 0 {
        return None;
    }
    let mut roll = rng.next_int_bound(total as i32);
    for (i, p) in potentials.iter().enumerate() {
        let w = p.weight.max(0);
        if roll < w {
            return Some(i);
        }
        roll -= w;
    }
    potentials.len().checked_sub(1)
}

/// [`draw_potential_index`] materialized — the `SpawnData` alone.
pub fn draw_potential(
    potentials: &[SpawnPotential],
    rng: &mut impl SpawnerRng,
) -> Option<SpawnData> {
    draw_potential_index(potentials, rng).map(|i| potentials[i].data.clone())
}

/// `EntityGetter.hasNearbyAlivePlayer`
/// `BaseSpawner.isNearPlayer`: a non-spectator,
/// alive player within `range` (3-D distance, squared compare).
pub fn has_nearby_alive_player(
    cx: f64,
    cy: f64,
    cz: f64,
    range: i32,
    probes: &[crate::access::PlayerProbe],
) -> bool {
    let r = range as f64;
    for p in probes {
        if p.spectator || !p.alive {
            continue;
        }
        // `EntityGetter` — `range < 0.0 || playerDist < range * range`.
        if range < 0 {
            return true;
        }
        let dx = p.pos.x - cx;
        let dy = p.pos.y - cy;
        let dz = p.pos.z - cz;
        if dx * dx + dy * dy + dz * dz < r * r {
            return true;
        }
    }
    false
}

impl World {
    /// `World.spawners` lookup (`Level.getBlockEntity` for the ticking copy).
    pub fn spawner(&self, pos: BlockPos) -> Option<&Spawner> {
        self.spawners.iter().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// `World.spawners` lookup (`Level.getBlockEntity` for the ticking copy).
    pub fn spawner_mut(&mut self, pos: BlockPos) -> Option<&mut Spawner> {
        self.spawners
            .iter_mut()
            .find(|(p, _)| *p == pos)
            .map(|(_, s)| s)
    }

    /// Scan a freshly loaded chunk for spawner BEs
    /// (`mob_spawner`/`spawner`/`trial_spawner` handled separately).
    pub fn register_spawners_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(
                                id,
                                "minecraft:mob_spawner" | "minecraft:spawner" | "mob_spawner"
                                    | "spawner"
                            )
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.spawners.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.spawners.push((p, Spawner::from_nbt(&tag)));
        }
    }

    /// Persist + drop spawners whose chunk is about to unload
    /// (`unload_furnaces_in_chunk` sibling, `furnace.rs:379`).
    pub fn unload_spawners_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, Spawner)> = self
            .spawners
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, s)| (*p, s.clone()))
            .collect();
        for (p, s) in &going {
            self.persist_spawner(*p, s);
        }
        self.spawners
            .retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Write the spawner state into its stored compound,
    /// creating `id` and the position when the compound is absent. Shared by the
    /// chunk-unload sweep and the autosave/shutdown persist.
    pub fn persist_spawner(&mut self, pos: BlockPos, s: &Spawner) {
        let mut nbt = self.block_entity(pos).cloned().unwrap_or_else(|| {
            let mut c = Compound::new();
            c.put_str("id", "minecraft:mob_spawner");
            c.put_int("x", pos.x);
            c.put_int("y", pos.y);
            c.put_int("z", pos.z);
            c
        });
        s.to_nbt(&mut nbt);
        put_empty_components(&mut nbt);
        self.set_block_entity(pos, nbt);
    }

    /// `sync_be_lists` arm — a block that just became a spawner gets a
    /// runtime entry (`ensure_furnace` sibling).
    pub fn ensure_spawner(&mut self, pos: BlockPos) {
        if self.spawners.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let s = self
            .block_entity(pos)
            .map(Spawner::from_nbt)
            .unwrap_or_default();
        self.spawners.push((pos, s));
    }

    /// Discard the old BE; do not save its state into a replacement compound
    pub fn remove_spawner(&mut self, pos: BlockPos) {
        self.spawners.retain(|(p, _)| *p != pos);
    }
}

/// `BlockEntity.saveWithoutMetadata` appends `components` after the subclass's own fields
/// an empty component map is `{}`. Every full save of a spawner's
/// compound (`SpawnerBlockEntity.saveWithoutMetadata`) carries it.
pub(crate) fn put_empty_components(nbt: &mut Compound) {
    if !nbt.contains_key("components") {
        nbt.insert("components", Tag::Compound(Compound::new()));
    }
}

#[cfg(test)]
mod load_save_shape_tests {
    //! `BaseSpawner.load`/`save` round trip: an empty
    //! `SpawnPotentials` list is data, not absence.
    use super::*;

    fn fresh_structure_spawner() -> Compound {
        // The shape `write_spawner_entity_id` writes for a generated fortress spawner.
        let mut nbt = Compound::new();
        nbt.put_str("id", "minecraft:mob_spawner");
        nbt.put_int("x", 1);
        nbt.put_int("y", 2);
        nbt.put_int("z", 3);
        nbt.put_short("Delay", 20);
        nbt.put_short("MinSpawnDelay", 200);
        nbt.put_short("MaxSpawnDelay", 800);
        nbt.put_short("SpawnCount", 4);
        nbt.put_short("MaxNearbyEntities", 6);
        nbt.put_short("RequiredPlayerRange", 16);
        nbt.put_short("SpawnRange", 4);
        let mut entity = Compound::new();
        entity.put_str("id", "minecraft:blaze");
        let mut data = Compound::new();
        data.insert("entity", Tag::Compound(entity));
        nbt.insert("SpawnData", Tag::Compound(data));
        nbt.insert("SpawnPotentials", Tag::List(List::new()));
        nbt
    }

    #[test]
    fn a_present_empty_spawn_potentials_list_stays_empty_across_load_and_save() {
        let nbt = fresh_structure_spawner();
        let s = Spawner::from_nbt(&nbt);
        assert!(s.potentials.is_empty(), "BaseSpawner.load: read(...) is present, so no orElseGet fallback");
        let mut saved = nbt.clone();
        s.to_nbt(&mut saved);
        assert_eq!(saved.get_list("SpawnPotentials").map(|l| l.len()), Some(0));
    }

    #[test]
    fn an_absent_spawn_potentials_key_falls_back_to_the_next_spawn_data() {
        let mut nbt = fresh_structure_spawner();
        nbt.remove("SpawnPotentials");
        let s = Spawner::from_nbt(&nbt);
        assert_eq!(s.potentials.len(), 1, "WeightedList.of(nextSpawnData)");
        assert_eq!(s.potentials[0].weight, 1);
    }
}
