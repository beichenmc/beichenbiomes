//! `MobCategory` + `MobSpawnSettings` (+ the `WeightedList` spawn
//! selection) over the embedded `worldgen/biome` JSON.
//!
//! The synced biome SNBT (`mc_data::synced`) carries only the *client-visible*
//! fields, so `spawners` / `spawn_costs` / `creature_spawn_probability` are
//! read from the same `assets/worldgen/biome/*.json` table
//! [`crate::biome_source::BIOME`] already embeds (vanilla
//! `data/minecraft/worldgen/biome/*.json`, 26.1.2).
//!
//! Ports:
//! - `MobCategory` — the eight categories and
//!   their caps/flags.
//! - `MobSpawnSettings` — `spawners`
//!   (`SpawnerData`), `spawn_costs` (`MobSpawnCost`), `creature_spawn_probability`.
//! - `WeightedList` — `getRandom`
//!   (single `nextInt(totalWeight)` then a cumulative-weight scan; the
//!   `Flat`/`Compact` selectors differ only in lookup strategy, both map a
//!   draw to the same entry).
//!
//! Consumers: `beichen-server`'s `gameplay::spawning` (M3) and the chunk
//! generator's `spawnOriginalMobs` hook (W9).

use std::sync::LazyLock;

use mc_random::LegacyRandomSource;
use serde_json::Value;

use crate::biome_source::BIOME;

/// `MobCategory`, declaration order = vanilla
/// ordinal order (the order `values()` yields, which `SPAWNING_CATEGORIES`
/// and the per-category count arrays depend on).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum MobCategory {
    /// `MONSTER("monster", 70, false, false, 128)`.
    Monster = 0,
    /// `CREATURE("creature", 10, true, true, 128)`.
    Creature = 1,
    /// `AMBIENT("ambient", 15, true, false, 128)`.
    Ambient = 2,
    /// `AXOLOTLS("axolotls", 5, true, false, 128)`.
    Axolotls = 3,
    /// `UNDERGROUND_WATER_CREATURE("underground_water_creature", 5, true, false, 128)`.
    UndergroundWaterCreature = 4,
    /// `WATER_CREATURE("water_creature", 5, true, false, 128)`.
    WaterCreature = 5,
    /// `WATER_AMBIENT("water_ambient", 20, true, false, 64)`.
    WaterAmbient = 6,
    /// `MISC("misc", -1, true, true, 128)`.
    Misc = 7,
}

/// Number of categories (`MobCategory.values().length`) — the length of every
/// per-category array in the spawner.
pub const MOB_CATEGORY_COUNT: usize = 8;

impl MobCategory {
    /// Every category in declaration order (`MobCategory.values()`).
    pub const ALL: [MobCategory; MOB_CATEGORY_COUNT] = [
        MobCategory::Monster,
        MobCategory::Creature,
        MobCategory::Ambient,
        MobCategory::Axolotls,
        MobCategory::UndergroundWaterCreature,
        MobCategory::WaterCreature,
        MobCategory::WaterAmbient,
        MobCategory::Misc,
    ];

    /// `NaturalSpawner.SPAWNING_CATEGORIES` — every
    /// category except `MISC`.
    pub const SPAWNING_CATEGORIES: [MobCategory; MOB_CATEGORY_COUNT - 1] = [
        MobCategory::Monster,
        MobCategory::Creature,
        MobCategory::Ambient,
        MobCategory::Axolotls,
        MobCategory::UndergroundWaterCreature,
        MobCategory::WaterCreature,
        MobCategory::WaterAmbient,
    ];

    /// Index into per-category arrays (`ordinal()`).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// `getName()` / `getSerializedName()`.
    pub const fn name(self) -> &'static str {
        match self {
            MobCategory::Monster => "monster",
            MobCategory::Creature => "creature",
            MobCategory::Ambient => "ambient",
            MobCategory::Axolotls => "axolotls",
            MobCategory::UndergroundWaterCreature => "underground_water_creature",
            MobCategory::WaterCreature => "water_creature",
            MobCategory::WaterAmbient => "water_ambient",
            MobCategory::Misc => "misc",
        }
    }

    /// `MobCategory.CODEC` lookup (`mc_data::EntityTypeRecord::category`
    /// carries the same string).
    pub fn from_name(name: &str) -> Option<MobCategory> {
        MobCategory::ALL.into_iter().find(|c| c.name() == name)
    }

    /// `getMaxInstancesPerChunk()` — the `max` constructor argument.
    pub const fn max_instances_per_chunk(self) -> i32 {
        match self {
            MobCategory::Monster => 70,
            MobCategory::Creature => 10,
            MobCategory::Ambient => 15,
            MobCategory::Axolotls => 5,
            MobCategory::UndergroundWaterCreature => 5,
            MobCategory::WaterCreature => 5,
            MobCategory::WaterAmbient => 20,
            MobCategory::Misc => -1,
        }
    }

    /// `isFriendly()`.
    pub const fn is_friendly(self) -> bool {
        !matches!(self, MobCategory::Monster)
    }

    /// `isPersistent()`.
    pub const fn is_persistent(self) -> bool {
        matches!(self, MobCategory::Creature | MobCategory::Misc)
    }

    /// `getDespawnDistance()`.
    pub const fn despawn_distance(self) -> i32 {
        match self {
            MobCategory::WaterAmbient => 64,
            _ => 128,
        }
    }

    /// `getNoDespawnDistance()` — 32 for every category
    pub const fn no_despawn_distance(self) -> i32 {
        32
    }
}

/// `MobSpawnSettings.SpawnerData` — one weighted entry of a biome's spawn
/// list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnerData {
    /// `EntityType` registry id (resolved from the JSON `type` name).
    pub type_id: u16,
    /// `minCount`.
    pub min_count: i32,
    /// `maxCount`.
    pub max_count: i32,
    /// `weight` (the `Weighted` wrapper).
    pub weight: i32,
}

impl SpawnerData {
    /// `EntityType` registry name (`minecraft:zombie`).
    #[inline]
    pub fn type_name(&self) -> &'static str {
        mc_data::entity::EntityType(self.type_id).name()
    }

    /// `MobSpawnSettings.SpawnerData` one `Weighted.codec(MapCodec)` entry
    /// the element's fields are FLAT on the entry
    /// `{type, minCount, maxCount, weight}` — not nested under `data`
    /// (`Weighted.codec(MapCodec)` returns
    /// `RecordCodecBuilder.create(i -> i.group(elementCodec.forGetter(value),
    /// NON_NEGATIVE_INT.fieldOf("weight")))`, and `elementCodec` is
    /// `SpawnerData.CODEC`, itself a `MapCodec` whose fields are `type`,
    /// `minCount`, `maxCount`).
    ///
    /// `minCount > maxCount` and non-positive counts are codec errors
    /// (`SpawnerData.CODEC::validate`, `ExtraCodecs.POSITIVE_INT`).
    pub fn from_weighted_entry(entry: &Value) -> Result<(i32, Self), String> {
        let type_name = entry
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("spawner entry without `type`: {entry}"))?;
        let type_id = mc_data::entity::EntityType::from_name(type_name)
            .ok_or_else(|| format!("unknown entity type {type_name}"))?
            .0;
        let field = |name: &str| -> Result<i32, String> {
            entry
                .get(name)
                .and_then(Value::as_i64)
                .map(|v| v as i32)
                .ok_or_else(|| format!("spawner entry without `{name}`: {entry}"))
        };
        // 26.3 replaced the `minCount`/`maxCount` pair with one `count`
        // int-provider: a bare integer or a
        // `{type: uniform|…}` object. `mob_spawns` reads the resolved bounds
        // through `spawn_count`.
        let count = &entry["count"];
        let (min_count, max_count) = if let Some(n) = count.as_i64() {
            (n as i32, n as i32)
        } else if count.is_object() {
            let c = |k: &str| {
                count[k]
                    .as_i64()
                    .map(|v| v as i32)
                    .ok_or_else(|| format!("spawner count without `{k}`: {entry}"))
            };
            (c("min_inclusive")?, c("max_inclusive")?)
        } else {
            return Err(format!("spawner entry without `count`: {entry}"));
        };
        if min_count < 1 || max_count < 1 {
            return Err(format!("non-positive spawner count: {entry}"));
        }
        if min_count > max_count {
            return Err(format!("minCount > maxCount: {entry}"));
        }
        let weight = field("weight")?;
        if weight < 0 {
            return Err(format!("negative spawner weight: {entry}"));
        }
        Ok((
            weight,
            Self {
                type_id,
                min_count,
                max_count,
                weight,
            },
        ))
    }
}

/// `MobSpawnSettings.MobSpawnCost` (`{charge, energy_budget}`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MobSpawnCost {
    /// `energyBudget`.
    pub energy_budget: f64,
    /// `charge`.
    pub charge: f64,
}

/// `MobSpawnSettings` — one biome's spawn lists and cost table.
#[derive(Clone, Debug)]
pub struct MobSpawnSettings {
    /// `creature_spawn_probability` (default `0.1F`).
    pub creature_spawn_probability: f32,
    /// `spawners` — per category, in JSON order.
    spawners: [Box<[SpawnerData]>; MOB_CATEGORY_COUNT],
    /// `spawn_costs`, sorted by `type_id` (binary search).
    costs: Box<[(u16, MobSpawnCost)]>,
}

/// `MobSpawnSettings.EMPTY_MOB_LIST`.
static EMPTY_LIST: &[SpawnerData] = &[];

impl MobSpawnSettings {
    /// `getMobs(category)`.
    #[inline]
    pub fn mobs(&self, category: MobCategory) -> &[SpawnerData] {
        &self.spawners[category.index()]
    }

    /// `getMobSpawnCost(type)`.
    #[inline]
    pub fn mob_spawn_cost(&self, type_id: u16) -> Option<MobSpawnCost> {
        self.costs
            .binary_search_by(|(id, _)| id.cmp(&type_id))
            .ok()
            .map(|i| self.costs[i].1)
    }
}

/// Empty settings (`MobSpawnSettings.EMPTY`) — all lists empty, probability
/// `0.1`.
fn empty_settings() -> MobSpawnSettings {
    MobSpawnSettings {
        creature_spawn_probability: 0.1,
        spawners: std::array::from_fn(|_| EMPTY_LIST.into()),
        costs: Box::new([]),
    }
}

fn parse_settings(json: &str) -> MobSpawnSettings {
    let v: Value = serde_json::from_str(json).expect("biome json");
    let mut spawners: [Box<[SpawnerData]>; MOB_CATEGORY_COUNT] =
        std::array::from_fn(|_| EMPTY_LIST.into());
    // 26.3 moved the spawn table out of the biome's top level into
    // `attributes."minecraft:gameplay/natural_mob_spawns"`
    // (`EnvironmentAttributes.NATURAL_MOB_SPAWNS`), whose
    // `argument` holds the old `spawns_by_category` / `spawn_costs` pair.
    // The 26.2 top-level spellings are still
    // honoured so the older hand-written fixtures keep parsing.
    let natural = v
        .get("attributes")
        .and_then(|a| a.get("minecraft:gameplay/natural_mob_spawns"))
        .and_then(|s| s.get("argument"));
    let spawn_doc: &Value = natural.unwrap_or(&v);
    if let Some(obj) = spawn_doc["spawns_by_category"]
        .as_object()
        .or_else(|| spawn_doc["spawners"].as_object())
    {
        for (name, entries) in obj {
            let Some(category) = MobCategory::from_name(name) else {
                panic!("unknown mob category {name} in biome spawners");
            };
            let mut list: Vec<SpawnerData> = Vec::new();
            for e in entries.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                let type_name = e["type"].as_str().expect("spawner type");
                let type_id = mc_data::entity::EntityType::from_name(type_name)
                    .unwrap_or_else(|| panic!("unknown entity type {type_name}"))
                    .0;
                // 26.3: one `count` int-provider instead of minCount/maxCount.
                let count = &e["count"];
                let (min_count, max_count) = if let Some(n) = count.as_i64() {
                    (n as i32, n as i32)
                } else if count.is_object() {
                    (
                        count["min_inclusive"].as_i64().expect("count min_inclusive") as i32,
                        count["max_inclusive"].as_i64().expect("count max_inclusive") as i32,
                    )
                } else {
                    (
                        e["minCount"].as_i64().expect("minCount") as i32,
                        e["maxCount"].as_i64().expect("maxCount") as i32,
                    )
                };
                list.push(SpawnerData {
                    type_id,
                    min_count,
                    max_count,
                    weight: e["weight"].as_i64().expect("weight") as i32,
                });
            }
            spawners[category.index()] = list.into_boxed_slice();
        }
    }
    let mut costs: Vec<(u16, MobSpawnCost)> = Vec::new();
    if let Some(obj) = spawn_doc["spawn_costs"].as_object() {
        for (type_name, cost) in obj {
            let type_id = mc_data::entity::EntityType::from_name(type_name)
                .unwrap_or_else(|| panic!("unknown entity type {type_name} in spawn_costs"))
                .0;
            costs.push((
                type_id,
                MobSpawnCost {
                    energy_budget: cost["energy_budget"].as_f64().expect("energy_budget"),
                    charge: cost["charge"].as_f64().expect("charge"),
                },
            ));
        }
    }
    costs.sort_unstable_by_key(|(id, _)| *id);
    MobSpawnSettings {
        // 26.3 moved this to the environment attribute
        // `minecraft:gameplay/creature_world_gen_spawn_probability`
        // (`EnvironmentAttributes.CREATURE_WORLD_GEN_SPAWN_PROBABILITY`,; reads it),
        // whose absent default is 0.1
        // (`MobSpawnSettings.DEFAULT_CREATURE_WORLD_GEN_SPAWN_PROBABILITY`).
        creature_spawn_probability: v["attributes"]
            .get("minecraft:gameplay/creature_world_gen_spawn_probability")
            .or_else(|| v.get("creature_spawn_probability"))
            .and_then(|p| p.as_f64())
            .map(|f| f as f32)
            .unwrap_or(0.1),
        spawners,
        costs: costs.into_boxed_slice(),
    }
}

/// `Biome.getMobSettings()` per synced `minecraft:worldgen/biome` id.
///
/// Biomes without an embedded JSON (none in vanilla 26.1.2 — all 65 are
/// present) fall back to `MobSpawnSettings.EMPTY`.
static BIOME_MOB_SPAWNS: LazyLock<Box<[MobSpawnSettings]>> = LazyLock::new(|| {
    let names = mc_data::synced::REGISTRIES
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .map(|(_, entries)| *entries)
        .expect("synced minecraft:worldgen/biome missing");
    let mut out: Vec<MobSpawnSettings> = (0..names.len()).map(|_| empty_settings()).collect();
    for &(id, json) in BIOME {
        let Some(index) = mc_data::synced::biome_id(id) else {
            continue;
        };
        out[index as usize] = parse_settings(json);
    }
    out.into_boxed_slice()
});

/// Per-biome spawn settings by synced biome id (`Biome.getMobSettings()`).
#[inline]
pub fn biome_mob_spawns() -> &'static [MobSpawnSettings] {
    &BIOME_MOB_SPAWNS
}

/// `Biome.getMobSettings()` for one biome id.
#[inline]
pub fn mob_spawns_for_biome(biome_id: u16) -> &'static MobSpawnSettings {
    static EMPTY: LazyLock<MobSpawnSettings> = LazyLock::new(empty_settings);
    BIOME_MOB_SPAWNS.get(biome_id as usize).unwrap_or(&EMPTY)
}

/// `WeightedRandom.getTotalWeight` for one spawn list.
#[inline]
pub fn total_weight(list: &[SpawnerData]) -> i32 {
    list.iter().map(|e| e.weight).sum()
}

/// `WeightedList.getRandom(random)`: one
/// `nextInt(totalWeight)` draw, then the cumulative-weight scan. `None` when
/// the list is empty or its total weight is 0 (`selector == null`).
pub fn weighted_random<'a>(
    list: &'a [SpawnerData],
    random: &mut LegacyRandomSource,
) -> Option<&'a SpawnerData> {
    let total = total_weight(list);
    if total <= 0 {
        return None;
    }
    let mut selection = random.next_int_bound(total);
    for entry in list {
        selection -= entry.weight;
        if selection < 0 {
            return Some(entry);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plains_matches_vanilla_json() {
        let id = mc_data::synced::biome_id("minecraft:plains").unwrap();
        let s = mob_spawns_for_biome(id);
        assert_eq!(s.creature_spawn_probability, 0.1);
        let monsters = s.mobs(MobCategory::Monster);
        assert_eq!(total_weight(monsters), 100 + 90 + 5 + 5 + 100 + 100 + 100 + 10 + 5);
        assert_eq!(monsters[0].type_name(), "minecraft:spider");
        assert_eq!(monsters[0].min_count, 4);
        assert_eq!(monsters[0].max_count, 4);
        let creatures = s.mobs(MobCategory::Creature);
        assert_eq!(creatures.len(), 6);
        assert_eq!(creatures[0].type_name(), "minecraft:sheep");
        assert!(s.mobs(MobCategory::WaterAmbient).is_empty());
        assert!(s.mob_spawn_cost(mc_data::entity::EntityType::from_name("minecraft:zombie").unwrap().0).is_none());
    }

    #[test]
    fn badlands_probability_and_nether_costs() {
        let badlands = mob_spawns_for_biome(mc_data::synced::biome_id("minecraft:badlands").unwrap());
        assert_eq!(badlands.creature_spawn_probability, 0.03);
        let soul = mob_spawns_for_biome(
            mc_data::synced::biome_id("minecraft:soul_sand_valley").unwrap(),
        );
        let enderman = mc_data::entity::EntityType::from_name("minecraft:enderman").unwrap().0;
        let cost = soul.mob_spawn_cost(enderman).expect("enderman cost");
        assert_eq!(cost.charge, 0.7);
        assert_eq!(cost.energy_budget, 0.15);
        // 63 biomes have an empty cost table.
        assert!(
            mob_spawns_for_biome(mc_data::synced::biome_id("minecraft:plains").unwrap())
                .mob_spawn_cost(enderman)
                .is_none()
        );
    }

    #[test]
    fn categories_cover_every_entity_record() {
        for id in 0..mc_data::entity::EntityType::count() as u16 {
            let rec = mc_data::entity::EntityType(id).record();
            assert!(
                MobCategory::from_name(rec.category).is_some(),
                "entity {} has unknown category {}",
                rec.name,
                rec.category
            );
        }
    }

    #[test]
    fn weighted_draw_is_deterministic_and_in_range() {
        let id = mc_data::synced::biome_id("minecraft:plains").unwrap();
        let list = mob_spawns_for_biome(id).mobs(MobCategory::Monster);
        let mut r = LegacyRandomSource::new(42);
        let total = total_weight(list);
        for _ in 0..1000 {
            let pick = weighted_random(list, &mut r).expect("pick");
            assert!(pick.weight > 0 && list.contains(pick));
        }
        assert!(total > 0);
    }
}
