//! Every vanilla `StatType` the server awards (`ServerStatsCounter`,
//! `Stats`).
//!
//! Vanilla keeps one counter map per `StatType` and `ServerStatsCounter`'s
//! `STATS_CODEC` is a dispatched map over
//! `BuiltInRegistries.STAT_TYPE`: the file is
//! `{"stats": {"minecraft:<category>": {"<entry id>": <int>}}, "DataVersion": n}`.
//! This port keeps all nine categories — `mined`, `crafted`, `used`, `broken`,
//! `picked_up`, `dropped`, `killed`, `killed_by` and `custom` — because each one
//! backs a scoreboard criterion (`minecraft.killed:minecraft.zombie`,
//! `minecraft.mined:minecraft.stone`, …) and the plugin API reads several.
//!
//! Award points ported (one O(1) map increment each, no tick work):
//!
//! | category | vanilla site |
//! |---|---|
//! | `killed` | `Player.killedEntity` → `Stats.ENTITY_KILLED` (`Player`) |
//! | `killed_by` | `ServerPlayer.die` → `Stats.ENTITY_KILLED_BY` (`ServerPlayer`) |
//! | `mined` | `Block.playerDestroy` → `Stats.BLOCK_MINED` (`Block`) |
//! | `crafted` | `ItemStack.onCraftedBy` → `Stats.ITEM_CRAFTED` |
//! | `used` | `Player.awardStat(Stats.ITEM_USED.get(item))` (`Consumable`, `KnowledgeBookItem`, …) |
//! | `broken` | `ServerPlayer.onEquippedItemBroken` → `Stats.ITEM_BROKEN` (`ServerPlayer`) |
//! | `picked_up` | `ItemEntity.playerTouch` → `Stats.ITEM_PICKED_UP` (`ItemEntity`) |
//! | `dropped` | `ServerPlayer.drop` → `Stats.ITEM_DROPPED` (`ServerPlayer`) |
//!
//! `custom` keeps the timers and event counters: `time_since_rest` /
//! `time_since_death` gain one per tick while alive/awake (`ServerPlayer`),
//! reset on death (`Player`) and on sleep; `play_time` /
//! `total_world_time` gain one every tick the player is ticked
//! (`ServerPlayer` — a dedicated server never runs the single-player
//! pause that splits them), and `leave_game` gains one on every removal
//! (`PlayerList` — kicks included);
//! `talked_to_villager` / `traded_with_villager` (`Villager`,
//! `MerchantResultSlot`), `raid_trigger` / `raid_win` (`Raid`)
//! and `target_hit` (`TargetBlock`) only ever increment. They reach the
//! client through `ClientboundAwardStats` (`sendStats`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Map, Value};
use uuid::Uuid;

/// `Stats.TIME_SINCE_REST`'s serialized id (`Stats`).
pub const TIME_SINCE_REST: &str = "minecraft:time_since_rest";
/// `Stats.TIME_SINCE_DEATH`'s serialized id (`Stats`).
pub const TIME_SINCE_DEATH: &str = "minecraft:time_since_death";
/// `Stats.PLAY_TIME`'s serialized id (`Stats`) — ticks the player has
/// actively been playing (`ServerPlayer`).
pub const PLAY_TIME: &str = "minecraft:play_time";
/// `Stats.TOTAL_WORLD_TIME`'s serialized id (`Stats`) — ticks with the
/// world open (`ServerPlayer`); identical to `PLAY_TIME` on a dedicated
/// server, which never runs single-player pause.
pub const TOTAL_WORLD_TIME: &str = "minecraft:total_world_time";
/// `Stats.LEAVE_GAME`'s serialized id (`Stats`) — every leave, kick
/// included (`PlayerList`).
pub const LEAVE_GAME: &str = "minecraft:leave_game";
/// `Stats.TALKED_TO_VILLAGER`'s serialized id (`Stats`).
pub const TALKED_TO_VILLAGER: &str = "minecraft:talked_to_villager";
/// `Stats.TRADED_WITH_VILLAGER`'s serialized id (`Stats`).
pub const TRADED_WITH_VILLAGER: &str = "minecraft:traded_with_villager";
/// `Stats.SLEEP_IN_BED`'s serialized id (`Stats`), awarded by
/// `ServerPlayer.startSleepInBed` through `BedBlock`'s slept-in-bed stat type
/// (`ServerPlayer`, `AbstractBedBlock`).
pub const SLEEP_IN_BED: &str = "minecraft:sleep_in_bed";
/// `Stats.SLEEP_IN_STRAW_BED`'s serialized id (`Stats`), awarded for a
/// `StrawBedBlock` (`StrawBedBlock`).
pub const SLEEP_IN_STRAW_BED: &str = "minecraft:sleep_in_straw_bed";
/// `Stats.RAID_TRIGGER`'s serialized id (`Stats`) — awarded by
/// `Raid.absorbRaidOmen` (`Raid`).
pub const RAID_TRIGGER: &str = "minecraft:raid_trigger";
/// `Stats.RAID_WIN`'s serialized id (`Stats`) — awarded to every hero
/// when the raid reaches `VICTORY` (`Raid`).
pub const RAID_WIN: &str = "minecraft:raid_win";

/// `Stats.TARGET_HIT`'s serialized id (`Stats`) — awarded by
/// `TargetBlock.onProjectileHit` (`TargetBlock`) when the projectile's
/// owner is a `ServerPlayer`.
pub const TARGET_HIT: &str = "minecraft:target_hit";

/// One vanilla `StatType` (`Stats`): its serialized registry name,
/// its `minecraft:stat_type` protocol id (the `StatEntry.stat_type` on the
/// wire, `registries.json`), and the registry its entries live in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StatCategory {
    /// `Stats.<X>`'s serialized id (`mined`, `killed`, …).
    pub name: &'static str,
    /// `minecraft:stat_type` protocol id: 0 `mined`, 1 `crafted`, 2 `used`,
    /// 3 `broken`, 4 `picked_up`, 5 `dropped`, 6 `killed`, 7 `killed_by`,
    /// 8 `custom` (`registries.json`).
    pub protocol_id: i32,
    /// The registry an entry id belongs to (`minecraft:block`,
    /// `minecraft:item`, `minecraft:entity_type`, `minecraft:custom_stat`).
    pub registry: &'static str,
}

impl StatCategory {
    /// `Stats.BLOCK_MINED` (`Stats`).
    pub const MINED: StatCategory = StatCategory { name: "mined", protocol_id: 0, registry: "minecraft:block" };
    /// `Stats.ITEM_CRAFTED` (`Stats`).
    pub const CRAFTED: StatCategory = StatCategory { name: "crafted", protocol_id: 1, registry: "minecraft:item" };
    /// `Stats.ITEM_USED` (`Stats`).
    pub const USED: StatCategory = StatCategory { name: "used", protocol_id: 2, registry: "minecraft:item" };
    /// `Stats.ITEM_BROKEN` (`Stats`).
    pub const BROKEN: StatCategory = StatCategory { name: "broken", protocol_id: 3, registry: "minecraft:item" };
    /// `Stats.ITEM_PICKED_UP` (`Stats`).
    pub const PICKED_UP: StatCategory = StatCategory { name: "picked_up", protocol_id: 4, registry: "minecraft:item" };
    /// `Stats.ITEM_DROPPED` (`Stats`).
    pub const DROPPED: StatCategory = StatCategory { name: "dropped", protocol_id: 5, registry: "minecraft:item" };
    /// `Stats.ENTITY_KILLED` (`Stats`).
    pub const KILLED: StatCategory = StatCategory { name: "killed", protocol_id: 6, registry: "minecraft:entity_type" };
    /// `Stats.ENTITY_KILLED_BY` (`Stats`).
    pub const KILLED_BY: StatCategory = StatCategory { name: "killed_by", protocol_id: 7, registry: "minecraft:entity_type" };
    /// `Stats.CUSTOM` (`Stats`).
    pub const CUSTOM: StatCategory = StatCategory { name: "custom", protocol_id: 8, registry: "minecraft:custom_stat" };

    /// Every category in `Stats` declaration order (`Stats`), which
    /// is also the `minecraft:stat_type` protocol order.
    pub const ALL: [StatCategory; 9] = [
        Self::MINED,
        Self::CRAFTED,
        Self::USED,
        Self::BROKEN,
        Self::PICKED_UP,
        Self::DROPPED,
        Self::KILLED,
        Self::KILLED_BY,
        Self::CUSTOM,
    ];

    /// The `"minecraft:<name>"` key `ServerStatsCounter` writes the category
    /// under (`STATS_CODEC`).
    pub fn key(self) -> String {
        format!("minecraft:{}", self.name)
    }

    /// The category whose serialized `StatType` name is `name`.
    ///
    /// `ObjectiveCriteria.byName` resolves the part before the `:` through
    /// `BuiltInRegistries.STAT_TYPE.getOptional(Identifier.bySeparator(part, '.'))`
    /// (`ObjectiveCriteria`), so the criteria name spells the
    /// registry id with dots: `minecraft.killed` → `minecraft:killed`. Both
    /// spellings are accepted here, and the bare name (`killed`) too.
    pub fn by_name(name: &str) -> Option<StatCategory> {
        let name = name.strip_prefix("minecraft.").or_else(|| name.strip_prefix("minecraft:")).unwrap_or(name);
        Self::ALL.into_iter().find(|c| c.name == name)
    }
}

/// Every `minecraft:custom` counter this port keeps, in `Stats` declaration
/// order (`Stats`).
pub const CUSTOM_STATS: [&str; 10] = [
    TIME_SINCE_DEATH,
    TIME_SINCE_REST,
    PLAY_TIME,
    TOTAL_WORLD_TIME,
    LEAVE_GAME,
    TALKED_TO_VILLAGER,
    TRADED_WITH_VILLAGER,
    RAID_TRIGGER,
    RAID_WIN,
    TARGET_HIT,
];

/// The `minecraft:used` counters this port awards, by item name
/// (`Stats.ITEM_USED`, `Stats`). Only items whose `use` override
/// vanilla credits are listed.
pub const USED_ITEMS: [&str; 1] = ["minecraft:knowledge_book"];

/// Dirty-set prefix for a counter outside `minecraft:custom`: `"<category>:<entry>"`.
/// A `minecraft:custom` counter keeps its bare stat id (every existing reader
/// and the JSON keying depend on that); the other categories are prefixed so
/// `send_stats` can type the `StatEntry`.
pub const CATEGORY_SEP: char = ':';

/// Statistics use the save schema version, not the network protocol number.
/// A protocol-sized value makes Vanilla run legacy migrations on modern keys.
pub const DATA_VERSION: i32 = mc_data::DATA_VERSION;

/// Known custom stat ids stored inline in [`ServerStatsCounter`] for zero-alloc
/// per-tick increments (`TIME_SINCE_DEATH`, `TIME_SINCE_REST`, etc.).
const STATIC_CUSTOM_STATS: [&str; 12] = [
    TIME_SINCE_DEATH,
    TIME_SINCE_REST,
    PLAY_TIME,
    TOTAL_WORLD_TIME,
    LEAVE_GAME,
    TALKED_TO_VILLAGER,
    TRADED_WITH_VILLAGER,
    SLEEP_IN_BED,
    SLEEP_IN_STRAW_BED,
    RAID_TRIGGER,
    RAID_WIN,
    TARGET_HIT,
];

#[inline]
fn static_custom_index(stat: &str) -> Option<usize> {
    match stat {
        TIME_SINCE_DEATH => Some(0),
        TIME_SINCE_REST => Some(1),
        PLAY_TIME => Some(2),
        TOTAL_WORLD_TIME => Some(3),
        LEAVE_GAME => Some(4),
        TALKED_TO_VILLAGER => Some(5),
        TRADED_WITH_VILLAGER => Some(6),
        SLEEP_IN_BED => Some(7),
        SLEEP_IN_STRAW_BED => Some(8),
        RAID_TRIGGER => Some(9),
        RAID_WIN => Some(10),
        TARGET_HIT => Some(11),
        _ => None,
    }
}

#[inline]
fn category_by_id(id: u8) -> Option<StatCategory> {
    StatCategory::ALL.get(id as usize).copied()
}

/// Resolve a `(category, entry)` pair to a compact `(cat_id: u8, entry_id: u16)` key
/// using `mc_data`'s static registry when runtime data is available. Unknown/non-registry
/// entries return `None` and fall back to the cold string `overflow` map.
#[inline]
fn try_index_stat(category: StatCategory, entry: &str) -> Option<(u8, u16)> {
    static HAS_MC_DATA: OnceLock<bool> = OnceLock::new();
    let ready = *HAS_MC_DATA.get_or_init(|| {
        mc_data::is_initialized() || mc_data::resolve_data_dir().is_ok()
    });
    if !ready {
        return None;
    }
    let id = mc_data::registry::protocol_id(category.registry, entry)?;
    let entry_id = u16::try_from(id).ok()?;
    Some((category.protocol_id as u8, entry_id))
}

#[inline]
fn resolve_indexed_name(cat_id: u8, entry_id: u16) -> Option<(StatCategory, &'static str)> {
    let cat = category_by_id(cat_id)?;
    let name = mc_data::registry::entry_name(cat.registry, i32::from(entry_id))?;
    Some((cat, name))
}

/// One vanilla `ServerStatsCounter`: nine typed counter maps plus the dirty set
/// `sendStats` drains.
///
/// Stored compactly with inline fixed slots for hot static custom stats (zero
/// `String` allocations per tick in [`Self::tick`]), a compact `(u8, u16)`
/// `FxHashMap` for standard registry entries, and a cold string overflow map
/// for non-registry / custom entries.
///
/// Equality is the counter values alone: `dirty` is the `setValue` bookkeeping
/// `ServerStatsCounter.sendStats` consumes and never survives a round trip.
#[derive(Clone, Debug, Default)]
pub struct ServerStatsCounter {
    /// Inline counts for [`STATIC_CUSTOM_STATS`] (`0` when unset).
    static_custom: [i32; STATIC_CUSTOM_STATS.len()],
    /// Bitmask of which [`STATIC_CUSTOM_STATS`] entries have been set/loaded.
    static_custom_set: u16,
    /// Bitmask of which [`STATIC_CUSTOM_STATS`] entries are dirty.
    static_custom_dirty: u16,
    /// Compact registry-indexed counters: `(category.protocol_id, registry_entry_id) -> count`.
    indexed: FxHashMap<(u8, u16), i32>,
    /// Dirty keys in `indexed`.
    indexed_dirty: FxHashSet<(u8, u16)>,
    /// Cold fallback for non-registry / custom string keys: `(category.protocol_id, entry) -> count`.
    overflow: BTreeMap<(u8, String), i32>,
    /// Dirty keys in `overflow`.
    overflow_dirty: BTreeSet<(u8, String)>,
}

impl PartialEq for ServerStatsCounter {
    fn eq(&self, other: &Self) -> bool {
        self.static_custom_set == other.static_custom_set
            && self.static_custom == other.static_custom
            && self.indexed == other.indexed
            && self.overflow == other.overflow
    }
}

impl Eq for ServerStatsCounter {}

impl ServerStatsCounter {
    /// `StatsCounter.getValue(Stat<?>)` for a `minecraft:custom` stat — 0 for a
    /// counter never awarded.
    pub fn get(&self, stat: &str) -> i32 {
        if let Some(idx) = static_custom_index(stat) {
            return self.static_custom[idx];
        }
        if let Some(key) = try_index_stat(StatCategory::CUSTOM, stat) {
            return self.indexed.get(&key).copied().unwrap_or(0);
        }
        self.overflow
            .iter()
            .find(|((c, k), _)| *c == StatCategory::CUSTOM.protocol_id as u8 && k == stat)
            .map(|(_, &v)| v)
            .unwrap_or(0)
    }

    /// `StatsCounter.getValue(Stat<?>)` for any other category — 0 when the
    /// entry was never awarded.
    pub fn get_stat(&self, category: StatCategory, entry: &str) -> i32 {
        if category == StatCategory::CUSTOM {
            return self.get(entry);
        }
        if let Some(key) = try_index_stat(category, entry) {
            return self.indexed.get(&key).copied().unwrap_or(0);
        }
        let cat_id = category.protocol_id as u8;
        self.overflow
            .iter()
            .find(|((c, k), _)| *c == cat_id && k == entry)
            .map(|(_, &v)| v)
            .unwrap_or(0)
    }

    /// `StatsCounter.getValue(Stats.ITEM_USED.get(item))` — 0 when unused.
    pub fn get_used(&self, item: &str) -> i32 {
        self.get_stat(StatCategory::USED, item)
    }

    #[inline]
    fn award_static_custom(&mut self, idx: usize, amount: i32) {
        let bit = 1u16 << idx;
        self.static_custom[idx] = self.static_custom[idx].saturating_add(amount);
        self.static_custom_set |= bit;
        self.static_custom_dirty |= bit;
    }

    #[inline]
    fn reset_static_custom(&mut self, idx: usize) {
        let bit = 1u16 << idx;
        self.static_custom[idx] = 0;
        self.static_custom_set |= bit;
        self.static_custom_dirty |= bit;
    }

    /// `StatsCounter.award(stat, amount)` — `increment` clamps at
    /// `Integer.MAX_VALUE` (`StatsCounter`) and every write goes
    /// through `setValue`, which marks the stat dirty.
    pub fn award(&mut self, stat: &str, amount: i32) {
        if let Some(idx) = static_custom_index(stat) {
            self.award_static_custom(idx, amount);
            return;
        }
        if let Some(key) = try_index_stat(StatCategory::CUSTOM, stat) {
            let e = self.indexed.entry(key).or_insert(0);
            *e = e.saturating_add(amount);
            self.indexed_dirty.insert(key);
            return;
        }
        let key = (StatCategory::CUSTOM.protocol_id as u8, stat.to_string());
        let e = self.overflow.entry(key.clone()).or_insert(0);
        *e = e.saturating_add(amount);
        self.overflow_dirty.insert(key);
    }

    /// `Player.awardStat(StatType.get(value), amount)` for a registry-typed
    /// category (`StatsCounter.increment` → `setValue`, /).
    pub fn award_stat(&mut self, category: StatCategory, entry: &str, amount: i32) {
        if category == StatCategory::CUSTOM {
            self.award(entry, amount);
            return;
        }
        if let Some(key) = try_index_stat(category, entry) {
            let e = self.indexed.entry(key).or_insert(0);
            *e = e.saturating_add(amount);
            self.indexed_dirty.insert(key);
            return;
        }
        let key = (category.protocol_id as u8, entry.to_string());
        let e = self.overflow.entry(key.clone()).or_insert(0);
        *e = e.saturating_add(amount);
        self.overflow_dirty.insert(key);
    }

    /// `Player.awardStat(Stats.ITEM_USED.get(item))` by one
    /// (`KnowledgeBookItem`).
    pub fn award_used(&mut self, item: &str) {
        self.award_stat(StatCategory::USED, item, 1);
    }

    /// `Player.resetStat(Stats.CUSTOM.get(stat))`.
    pub fn reset(&mut self, stat: &str) {
        if let Some(idx) = static_custom_index(stat) {
            self.reset_static_custom(idx);
            return;
        }
        if let Some(key) = try_index_stat(StatCategory::CUSTOM, stat) {
            self.indexed.insert(key, 0);
            self.indexed_dirty.insert(key);
            return;
        }
        let key = (StatCategory::CUSTOM.protocol_id as u8, stat.to_string());
        self.overflow.insert(key.clone(), 0);
        self.overflow_dirty.insert(key);
    }

    /// `ServerStatsCounter.markAllDirty` — `PlayerList.placeNewPlayer`
    /// runs it on join (`PlayerList`), so the client's first
    /// `REQUEST_STATS` receives the loaded counters. Vanilla adds
    /// `this.stats.keySet()`, so a counter that was never set is absent from the
    /// reply rather than sent as 0 (`StatsCounter.getValue` returns the
    /// `defaultReturnValue()` without storing an entry, `StatsCounter`).
    pub fn mark_all_dirty(&mut self) {
        self.static_custom_dirty |= self.static_custom_set;
        self.indexed_dirty.extend(self.indexed.keys().copied());
        self.overflow_dirty.extend(self.overflow.keys().cloned());
    }

    /// `ServerStatsCounter.getDirty`: hand out the dirty ids and
    /// clear the set.
    pub fn take_dirty(&mut self) -> Vec<(String, i32)> {
        let mut out = Vec::new();
        let mut mask = self.static_custom_dirty;
        self.static_custom_dirty = 0;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            out.push((STATIC_CUSTOM_STATS[idx].to_string(), self.static_custom[idx]));
        }
        for key @ (cat_id, entry_id) in self.indexed_dirty.drain() {
            let val = self.indexed.get(&key).copied().unwrap_or(0);
            if let Some((cat, name)) = resolve_indexed_name(cat_id, entry_id) {
                let wire_key = if cat == StatCategory::CUSTOM {
                    name.to_string()
                } else {
                    format!("{}{CATEGORY_SEP}{name}", cat.name)
                };
                out.push((wire_key, val));
            }
        }
        for key in std::mem::take(&mut self.overflow_dirty) {
            let val = self.overflow.get(&key).copied().unwrap_or(0);
            let (cat_id, entry) = key;
            let wire_key = match category_by_id(cat_id) {
                Some(cat) if cat != StatCategory::CUSTOM => {
                    format!("{}{CATEGORY_SEP}{entry}", cat.name)
                }
                _ => entry,
            };
            out.push((wire_key, val));
        }
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// `ServerPlayer` (`ServerPlayer`): `TIME_SINCE_DEATH` while
    /// alive, `TIME_SINCE_REST` only while awake, and both session timers
    /// (`PLAY_TIME` / `TOTAL_WORLD_TIME`) every tick the player is ticked —
    /// a dedicated server never runs the single-player pause that splits
    /// the two. Zero heap allocations.
    #[inline]
    pub fn tick(&mut self, alive: bool, sleeping: bool) {
        if alive {
            self.award_static_custom(0, 1);
        }
        if !sleeping {
            self.award_static_custom(1, 1);
        }
        self.award_static_custom(2, 1);
        self.award_static_custom(3, 1);
    }

    /// `ServerPlayer.die` (`ServerPlayer`) and
    /// `Player.die`'s respawn bookkeeping (`Player`).
    #[inline]
    pub fn reset_on_death(&mut self) {
        self.reset_static_custom(0);
        self.reset_static_custom(1);
    }

    /// `ServerPlayer.startSleeping` (`ServerPlayer`).
    #[inline]
    pub fn reset_on_sleep(&mut self) {
        self.reset_static_custom(1);
    }

    /// `PlayerList` (`PlayerList`): every leave, kick or clean
    /// disconnect, increments `LEAVE_GAME` once before the save.
    #[inline]
    pub fn award_on_leave(&mut self) {
        self.award_static_custom(4, 1);
    }

    /// `<world>/players/stats/<uuid>.json` (`ServerStatsCounter::parse`/`save`; the
    /// `PlayerDataStorage` sibling directory, `LevelResource.PLAYER_STATS_DIR` = `players/stats`).
    pub fn path(world_dir: &Path, uuid: &Uuid) -> PathBuf {
        world_dir.join("players/stats").join(format!("{uuid}.json"))
    }

    /// Read the counters; a missing or malformed file is a fresh counter (vanilla logs and starts empty).
    /// The text this process last queued for the file answers first (`fswriter::read_text`).
    pub fn read(world_dir: &Path, uuid: &Uuid) -> Self {
        match crate::fswriter::read_text(&Self::path(world_dir, uuid)) {
            Ok(text) => Self::from_json(&text),
            Err(_) => Self::default(),
        }
    }

    /// `ServerStatsCounter.parse`: `STATS_CODEC` is a dispatched map
    /// over the `minecraft:stat_type` registry, so each `{"minecraft:<stat_type>":
    /// {"<entry>": n}}` object belongs to that category. Key by entry id, as
    /// vanilla keys by the registry value.
    pub fn from_json(text: &str) -> Self {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let mut out = Self::default();
        let Some(stats) = v.get("stats").and_then(Value::as_object) else {
            return out;
        };
        for (key, cat) in stats {
            let Some(category) = key
                .strip_prefix("minecraft:")
                .and_then(StatCategory::by_name)
            else {
                continue;
            };
            let Some(entries) = cat.as_object() else { continue };
            for (entry, n) in entries {
                let Some(n) = n.as_i64() else { continue };
                let n = n.clamp(0, i32::MAX as i64) as i32;
                if category == StatCategory::CUSTOM
                    && let Some(idx) = static_custom_index(entry)
                {
                    out.static_custom[idx] = n;
                    out.static_custom_set |= 1u16 << idx;
                } else if let Some(key) = try_index_stat(category, entry) {
                    out.indexed.insert(key, n);
                } else {
                    out.overflow
                        .insert((category.protocol_id as u8, entry.clone()), n);
                }
            }
        }
        out
    }

    /// `ServerStatsCounter.toJson`: everything under `stats`, keyed
    /// by category, plus `DataVersion`. Vanilla encodes `this.stats`, the map of
    /// *set* counters, so a counter that was never set is absent
    /// (`StatsCounter`).
    pub fn to_json(&self) -> String {
        let mut by_cat: [Map<String, Value>; 9] = std::array::from_fn(|_| Map::new());
        let mut set_mask = self.static_custom_set;
        while set_mask != 0 {
            let idx = set_mask.trailing_zeros() as usize;
            set_mask &= set_mask - 1;
            by_cat[StatCategory::CUSTOM.protocol_id as usize].insert(
                STATIC_CUSTOM_STATS[idx].to_string(),
                Value::from(self.static_custom[idx]),
            );
        }
        for (&(cat_id, entry_id), &val) in &self.indexed {
            if let Some((cat, name)) = resolve_indexed_name(cat_id, entry_id) {
                by_cat[cat.protocol_id as usize].insert(name.to_string(), Value::from(val));
            }
        }
        for ((cat_id, entry), &val) in &self.overflow {
            if let Some(slot) = by_cat.get_mut(*cat_id as usize) {
                slot.insert(entry.clone(), Value::from(val));
            }
        }
        let mut stats = Map::new();
        // Keep CUSTOM first when present, followed by the remaining categories in declaration order.
        let custom_idx = StatCategory::CUSTOM.protocol_id as usize;
        if !by_cat[custom_idx].is_empty() {
            let customs = std::mem::take(&mut by_cat[custom_idx]);
            stats.insert(StatCategory::CUSTOM.key(), Value::Object(customs));
        }
        for category in StatCategory::ALL {
            if category == StatCategory::CUSTOM {
                continue;
            }
            let entries = std::mem::take(&mut by_cat[category.protocol_id as usize]);
            if !entries.is_empty() {
                stats.insert(category.key(), Value::Object(entries));
            }
        }
        let mut root = Map::new();
        root.insert("stats".to_string(), Value::Object(stats));
        root.insert("DataVersion".to_string(), Value::from(DATA_VERSION));
        serde_json::to_string(&Value::Object(root)).unwrap_or_default()
    }

    /// Queue the file write (`stats/<uuid>.json`); reads in this process answer from the queued text.
    pub fn save(&self, world_dir: &Path, uuid: &Uuid) -> std::io::Result<()> {
        crate::fswriter::write_text_file(Self::path(world_dir, uuid), self.to_json(), "player stats");
        crate::playerdata::note_save(uuid);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_tick_and_reset_like_server_player_tick() {
        let mut s = ServerStatsCounter::default();
        s.tick(true, false);
        assert_eq!(s.get(TIME_SINCE_REST), 1);
        assert_eq!(s.get(TIME_SINCE_DEATH), 1);
        // Sleeping: rest freezes, death keeps counting.
        s.tick(true, true);
        assert_eq!(s.get(TIME_SINCE_REST), 1);
        assert_eq!(s.get(TIME_SINCE_DEATH), 2);
        // Dead: neither counts (`isAlive()` gates the death counter too).
        s.tick(false, false);
        assert_eq!(s.get(TIME_SINCE_REST), 2);
        assert_eq!(s.get(TIME_SINCE_DEATH), 2);
        // The session timers count every tick the player is ticked, dead or
        // sleeping: a dedicated server has no single-player pause to split
        // `PLAY_TIME` from `TOTAL_WORLD_TIME` (`ServerPlayer`).
        assert_eq!(s.get(PLAY_TIME), 3);
        assert_eq!(s.get(TOTAL_WORLD_TIME), 3);
        assert_eq!(s.get(LEAVE_GAME), 0, "leaving is no tick work");
        s.reset_on_sleep();
        assert_eq!(s.get(TIME_SINCE_REST), 0);
        s.reset_on_death();
        assert_eq!(s.get(TIME_SINCE_DEATH), 0);
        assert_eq!(s.get(TIME_SINCE_REST), 0);
    }

    /// `PlayerList` (`PlayerList`): one leave per removal, saved
    /// with the rest of the counters and counted again on the next quit.
    #[test]
    fn leaving_counts_once_per_removal_and_round_trips() {
        let mut s = ServerStatsCounter::default();
        s.award_on_leave();
        assert_eq!(s.get(LEAVE_GAME), 1);
        let json = s.to_json();
        let read = ServerStatsCounter::from_json(&json);
        assert_eq!(read.get(LEAVE_GAME), 1, "the leave counter survives the file: {json}");
        let mut read = read;
        read.award_on_leave();
        assert_eq!(read.get(LEAVE_GAME), 2, "a second session's quit increments, never resets");
        // The leave is a dirty stat for the final `sendStats` — no scan of
        // the counter map beyond the dirty set.
        let dirty = read.take_dirty();
        assert!(dirty.contains(&(LEAVE_GAME.to_string(), 2)), "dirty carries the leave: {dirty:?}");
    }

    #[test]
    fn json_round_trips_through_a_temp_dir() {
        let mut s = ServerStatsCounter::default();
        s.award(TIME_SINCE_REST, 72001);
        s.award(TIME_SINCE_DEATH, 5);
        let uuid = Uuid::from_u128(0x1234_5678_9abc_def0);
        let dir = std::env::temp_dir().join(format!("beichen-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        s.save(&dir, &uuid).expect("save");
        crate::fswriter::drain();
        assert!(ServerStatsCounter::path(&dir, &uuid).is_file(), "players/stats/<uuid>.json");
        assert_eq!(ServerStatsCounter::read(&dir, &uuid), s);
        // A vanilla-shaped file with extra categories keeps the two counters.
        let text = r#"{"stats":{"minecraft:custom":{"minecraft:time_since_rest":24000,"minecraft:play_time":99},"minecraft:mined":{"minecraft:stone":3}},"DataVersion":3953}"#;
        let from_vanilla = ServerStatsCounter::from_json(text);
        assert_eq!(from_vanilla.get(TIME_SINCE_REST), 24000);
        assert_eq!(from_vanilla.get(TIME_SINCE_DEATH), 0);
        assert_eq!(from_vanilla.get(PLAY_TIME), 99, "a vanilla session timer loads");
        let saved: serde_json::Value = serde_json::from_str(&from_vanilla.to_json()).unwrap();
        assert_eq!(saved["DataVersion"], mc_data::DATA_VERSION);
        assert_eq!(saved["stats"]["minecraft:mined"]["minecraft:stone"], 3);
        assert_eq!(
            saved["stats"]["minecraft:custom"]["minecraft:play_time"], 99,
            "a loaded session timer is written back, never dropped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Stats.ITEM_USED` (`Stats`) rides its own category: it survives
    /// a round trip as `minecraft:used`, and the dirty set distinguishes it
    /// from a custom counter of the same name.
    #[test]
    fn used_counters_round_trip_under_their_own_category() {
        let mut s = ServerStatsCounter::default();
        assert_eq!(s.get_used("minecraft:knowledge_book"), 0);
        s.award_used("minecraft:knowledge_book");
        s.award_used("minecraft:knowledge_book");
        assert_eq!(s.get_used("minecraft:knowledge_book"), 2);
        let dirty = s.take_dirty();
        assert_eq!(
            dirty,
            vec![(format!("used:minecraft:knowledge_book"), 2)],
            "the dirty id is category-prefixed so the wire encoder can type it"
        );
        let json = s.to_json();
        assert!(json.contains("\"minecraft:used\""), "the used category is written: {json}");
        assert_eq!(ServerStatsCounter::from_json(&json), s, "round trip");
        // A vanilla file with only the used category still loads (no custom
        // category at all).
        let only_used = r#"{"stats":{"minecraft:used":{"minecraft:knowledge_book":3}}}"#;
        let read = ServerStatsCounter::from_json(only_used);
        assert_eq!(read.get_used("minecraft:knowledge_book"), 3);
        assert_eq!(read.get(TIME_SINCE_REST), 0);
        // A rejoin re-sends the counter (`markAllDirty`).
        let mut read = read;
        read.mark_all_dirty();
        assert_eq!(
            read.take_dirty(),
            vec![("used:minecraft:knowledge_book".to_string(), 3)],
            "a rejoin re-sends the used counter (`ServerStatsCounter.markAllDirty`)"
        );
    }

    /// Every `StatType` (`Stats`) is its own counter map with its own
    /// `minecraft:stat_type` protocol id (`registries.json`), and all of them
    /// round-trip through the file under their `"minecraft:<category>"` key.
    #[test]
    fn every_stat_category_has_its_own_map_and_protocol_id() {
        let mut s = ServerStatsCounter::default();
        s.award_stat(StatCategory::MINED, "minecraft:stone", 3);
        s.award_stat(StatCategory::CRAFTED, "minecraft:crafting_table", 1);
        s.award_stat(StatCategory::USED, "minecraft:bow", 4);
        s.award_stat(StatCategory::BROKEN, "minecraft:diamond_pickaxe", 1);
        s.award_stat(StatCategory::PICKED_UP, "minecraft:rotten_flesh", 2);
        s.award_stat(StatCategory::DROPPED, "minecraft:dirt", 5);
        s.award_stat(StatCategory::KILLED, "minecraft:zombie", 6);
        s.award_stat(StatCategory::KILLED_BY, "minecraft:creeper", 1);
        s.award(TIME_SINCE_REST, 9);
        // Every counter is its own cell: the same string in two categories is
        // two counters.
        s.award_stat(StatCategory::MINED, "minecraft:bow", 7);
        assert_eq!(s.get_stat(StatCategory::MINED, "minecraft:stone"), 3);
        assert_eq!(s.get_stat(StatCategory::MINED, "minecraft:bow"), 7);
        assert_eq!(s.get_stat(StatCategory::USED, "minecraft:bow"), 4, "categories never share a map");
        assert_eq!(s.get_stat(StatCategory::KILLED, "minecraft:zombie"), 6);
        assert_eq!(s.get(TIME_SINCE_REST), 9);
        // Protocol ids match the registry (`minecraft:stat_type`).
        assert_eq!(
            StatCategory::ALL.map(|c| c.protocol_id),
            [0, 1, 2, 3, 4, 5, 6, 7, 8],
            "STAT_TYPE protocol ids in Stats declaration order"
        );
        assert_eq!(StatCategory::KILLED.protocol_id, 6);
        assert_eq!(StatCategory::KILLED_BY.protocol_id, 7);
        assert_eq!(StatCategory::CUSTOM.protocol_id, 8);
        // The file keeps vanilla's shape: one object per category.
        let json = s.to_json();
        for c in StatCategory::ALL {
            let key = format!("\"{}\"", c.key());
            assert!(json.contains(&key), "{c:?} must be written under {key}: {json}");
        }
        assert_eq!(ServerStatsCounter::from_json(&json), s, "every category round-trips");
        // `minecraft.killed:minecraft.zombie` is what the criteria resolve.
        assert_eq!(StatCategory::by_name("killed"), Some(StatCategory::KILLED));
        assert_eq!(StatCategory::by_name("killed_by"), Some(StatCategory::KILLED_BY));
        assert_eq!(StatCategory::by_name("nope"), None);
    }

    #[test]
    fn missing_file_and_garbage_start_empty() {
        let uuid = Uuid::from_u128(7);
        let dir = std::env::temp_dir().join("beichen-stats-none");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(ServerStatsCounter::read(&dir, &uuid), ServerStatsCounter::default());
        assert_eq!(ServerStatsCounter::from_json("not json"), ServerStatsCounter::default());
    }

    #[test]
    fn tick_uses_inline_static_custom_without_map_allocations() {
        let mut s = ServerStatsCounter::default();
        for _ in 0..100 {
            s.tick(true, false);
        }
        assert!(s.indexed.is_empty());
        assert!(s.overflow.is_empty());
        assert!(s.indexed_dirty.is_empty());
        assert!(s.overflow_dirty.is_empty());
        assert_eq!(s.get(TIME_SINCE_DEATH), 100);
        assert_eq!(s.get(TIME_SINCE_REST), 100);
        assert_eq!(s.get(PLAY_TIME), 100);
        assert_eq!(s.get(TOTAL_WORLD_TIME), 100);
        let dirty = s.take_dirty();
        assert_eq!(
            dirty,
            vec![
                (PLAY_TIME.to_string(), 100),
                (TIME_SINCE_DEATH.to_string(), 100),
                (TIME_SINCE_REST.to_string(), 100),
                (TOTAL_WORLD_TIME.to_string(), 100),
            ]
        );
        assert!(s.take_dirty().is_empty());
    }
}
