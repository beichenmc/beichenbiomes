//! `TrialSpawner` + `TrialSpawnerStateData` + `TrialSpawnerConfig`
//! the trial
//! chamber spawner's persisted state, its datapack config registry and the
//! pure-data pieces of the state machine.
//!
//! The tick driver lives in `beichen_server::gameplay::spawner`
//! (`trial_tick` — the `TrialSpawner.tickServer` port): the state machine
//! spawns entities, ejects loot and writes the block state, so it needs the
//! live server exactly like the `BaseSpawner` driver.
//!
//! Vanilla anchors:
//! - state list + ordinals: `TrialSpawnerState`
//! - config codec + calc helpers: `TrialSpawnerConfig`
//! - data fields + NBT keys: `TrialSpawnerStateData` (`registered_players`,
//!   `current_mobs`, `cooldown_ends_at`, `next_mob_spawns_at`,
//!   `total_mobs_spawned`, `spawn_data`, `ejecting_loot_table`)
//! - full config + NBT keys: `TrialSpawner`

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::spawner::{SpawnData, SpawnPotential, SpawnerRng};
use crate::state::World;

/// `TrialSpawner.DEFAULT_TARGET_COOLDOWN_LENGTH` (3 full Minecraft days).
pub const DEFAULT_TARGET_COOLDOWN_LENGTH: i32 = 36000;
/// `TrialSpawner.DEFAULT_PLAYER_SCAN_RANGE`.
pub const DEFAULT_PLAYER_SCAN_RANGE: i32 = 14;
/// `TrialSpawner.MAX_MOB_TRACKING_DISTANCE_SQR` (`Mth.square(47)`).
pub const MAX_MOB_TRACKING_DISTANCE_SQR: f64 = 47.0 * 47.0;
/// `TrialSpawnerState.TIME_BETWEEN_EACH_EJECTION` (`Mth.floor(30.0F)`).
pub const TIME_BETWEEN_EACH_EJECTION: f32 = 30.0;
/// `TrialSpawnerState.DELAY_BEFORE_EJECT_AFTER_KILLING_LAST_MOB`.
pub const DELAY_BEFORE_EJECT_AFTER_KILLING_LAST_MOB: f32 = 40.0;

static TRIAL_SPAWNER_CONFIGS: OnceLock<&'static [(&'static str, &'static str)]> = OnceLock::new();

fn collect_configs(
    dir: &Path,
    rel: &str,
    out: &mut Vec<(String, String)>,
) -> Result<(), mc_data::DataError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", dir.display())))?;
    for entry in entries {
        let path: PathBuf = entry
            .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", dir.display())))?
            .path();
        let seg = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let next_rel = if rel.is_empty() {
            seg
        } else {
            format!("{rel}/{seg}")
        };
        if path.is_dir() {
            collect_configs(&path, &next_rel, out)?;
        } else if path.extension().is_some_and(|e| e == "json") {
            let body = std::fs::read_to_string(&path)
                .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", path.display())))?;
            let id = next_rel.strip_suffix(".json").unwrap_or(&next_rel);
            out.push((format!("minecraft:{id}"), body));
        }
    }
    Ok(())
}

fn load_configs() -> Result<&'static [(&'static str, &'static str)], mc_data::DataError> {
    if let Some(cached) = TRIAL_SPAWNER_CONFIGS.get() {
        return Ok(cached);
    }
    let dir = mc_data::resolve_asset_path(
        "world/trial_spawner",
        Some("crates/beichen-world/assets/trial_spawner"),
    )?;
    let mut entries = Vec::new();
    collect_configs(&dir, "", &mut entries)?;
    entries.sort();
    let leaked_vec: Vec<(&'static str, &'static str)> = entries
        .into_iter()
        .map(|(k, v)| {
            (
                &*Box::leak(k.into_boxed_str()),
                &*Box::leak(v.into_boxed_str()),
            )
        })
        .collect();
    let leaked: &'static [(&'static str, &'static str)] = Box::leak(leaked_vec.into_boxed_slice());
    let _ = TRIAL_SPAWNER_CONFIGS.set(leaked);
    Ok(TRIAL_SPAWNER_CONFIGS.get().copied().unwrap_or(leaked))
}

fn configs_slice() -> &'static [(&'static str, &'static str)] {
    load_configs().unwrap_or_else(|e| panic!("failed to load trial_spawner configs: {e}"))
}

/// Eagerly loads trial spawner configurations from the active runtime data directory.
pub fn init_configs() -> Result<(), mc_data::DataError> {
    load_configs().map(|_| ())
}

/// `TrialSpawnerState` — enum order is the
/// `trial_spawner_state` block-state property order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrialSpawnerState {
    Inactive,
    WaitingForPlayers,
    Active,
    WaitingForRewardEjection,
    EjectingReward,
    Cooldown,
}

impl TrialSpawnerState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::WaitingForPlayers => "waiting_for_players",
            Self::Active => "active",
            Self::WaitingForRewardEjection => "waiting_for_reward_ejection",
            Self::EjectingReward => "ejecting_reward",
            Self::Cooldown => "cooldown",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "inactive" => Self::Inactive,
            "waiting_for_players" => Self::WaitingForPlayers,
            "active" => Self::Active,
            "waiting_for_reward_ejection" => Self::WaitingForRewardEjection,
            "ejecting_reward" => Self::EjectingReward,
            "cooldown" => Self::Cooldown,
            _ => return None,
        })
    }

    /// `TrialSpawnerState.lightLevel`.
    pub fn light_level(self) -> i32 {
        match self {
            Self::Inactive | Self::Cooldown => 0,
            _ => 8,
        }
    }

    /// `TrialSpawnerState.spinningMobSpeed` — the display-entity spin step;
    /// `-1.0` means "no spinning mob" (`hasSpinningMob`).
    pub fn spinning_mob_speed(self) -> f64 {
        match self {
            Self::WaitingForPlayers => 200.0,
            Self::Active => 1000.0,
            _ => -1.0,
        }
    }

    /// `TrialSpawnerState.hasSpinningMob()`.
    pub fn has_spinning_mob(self) -> bool {
        self.spinning_mob_speed() >= 0.0
    }

    /// `TrialSpawnerState.isCapableOfSpawning` — the `clientTick` ambient
    /// sound gate.
    pub fn is_capable_of_spawning(self) -> bool {
        matches!(self, Self::WaitingForPlayers | Self::Active)
    }
}

/// `TrialSpawnerConfig`.
#[derive(Clone, Debug)]
pub struct TrialSpawnerConfig {
    pub spawn_range: i32,
    pub total_mobs: f32,
    pub simultaneous_mobs: f32,
    pub total_mobs_added_per_player: f32,
    pub simultaneous_mobs_added_per_player: f32,
    pub ticks_between_spawn: i32,
    /// `spawnPotentialsDefinition` — `{data, weight}` entries.
    pub spawn_potentials: Vec<SpawnPotential>,
    /// `lootTablesToEject` — `{data: <loot table id>, weight}` entries.
    pub loot_tables_to_eject: Vec<(String, i32)>,
    /// `itemsToDropWhenOminous` (ominous-only; kept for NBT fidelity).
    pub items_to_drop_when_ominous: String,
}

const DEFAULT_LOOT_TABLES_TO_EJECT: [(&str, i32); 2] = [
    ("minecraft:spawners/trial_chamber/consumables", 1),
    ("minecraft:spawners/trial_chamber/key", 1),
];
const DEFAULT_ITEMS_TO_DROP_WHEN_OMINOUS: &str =
    "minecraft:spawners/trial_chamber/items_to_drop_when_ominous";

impl Default for TrialSpawnerConfig {
    /// `TrialSpawnerConfig.Builder` defaults.
    fn default() -> Self {
        Self {
            spawn_range: 4,
            total_mobs: 6.0,
            simultaneous_mobs: 2.0,
            total_mobs_added_per_player: 2.0,
            simultaneous_mobs_added_per_player: 1.0,
            ticks_between_spawn: 40,
            spawn_potentials: Vec::new(),
            loot_tables_to_eject: DEFAULT_LOOT_TABLES_TO_EJECT
                .iter()
                .map(|(id, weight)| ((*id).to_string(), *weight))
                .collect(),
            items_to_drop_when_ominous: DEFAULT_ITEMS_TO_DROP_WHEN_OMINOUS.to_string(),
        }
    }
}

impl TrialSpawnerConfig {
    /// Field-for-field default check used by `FullConfig`'s optional fields; does not serialize NBT.
    pub(crate) fn is_default(&self) -> bool {
        self.spawn_range == 4
            && self.total_mobs == 6.0
            && self.simultaneous_mobs == 2.0
            && self.total_mobs_added_per_player == 2.0
            && self.simultaneous_mobs_added_per_player == 1.0
            && self.ticks_between_spawn == 40
            && self.spawn_potentials.is_empty()
            && self.loot_tables_to_eject.len() == DEFAULT_LOOT_TABLES_TO_EJECT.len()
            && self
                .loot_tables_to_eject
                .iter()
                .zip(DEFAULT_LOOT_TABLES_TO_EJECT.iter())
                .all(|((id, weight), (default_id, default_weight))| {
                    id == default_id && weight == default_weight
                })
            && self.items_to_drop_when_ominous == DEFAULT_ITEMS_TO_DROP_WHEN_OMINOUS
    }
    /// `Codec.FLOAT`-shaped read: accepts `Float`/`Double`/`Int` (JSON
    /// `JsonOps` narrows integral numbers to `Int`, non-integral to `Double`).
    fn num_f32(tag: &Compound, key: &str) -> Option<f32> {
        match tag.get(key)? {
            Tag::Float(v) => Some(*v),
            Tag::Double(v) => Some(*v as f32),
            Tag::Int(v) => Some(*v as f32),
            Tag::Short(v) => Some(*v as f32),
            Tag::Byte(v) => Some(*v as f32),
            _ => None,
        }
    }

    /// `TrialSpawnerConfig.DIRECT_CODEC` decode from a JSON document
    /// (the datapack registry files).
    pub fn from_json(json: &str) -> Self {
        let value: serde_json::Value =
            serde_json::from_str(json).unwrap_or_else(|e| panic!("trial spawner config JSON: {e}"));
        let tag = json_to_nbt(&value);
        match tag {
            Tag::Compound(c) => Self::from_nbt(&c),
            _ => Self::default(),
        }
    }

    /// `TrialSpawnerConfig.DIRECT_CODEC` decode from NBT (the inline-holder
    /// form the block entity writes after `overrideEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let d = Self::default();
        let mut cfg = Self {
            spawn_range: tag.get_int("spawn_range").unwrap_or(d.spawn_range),
            total_mobs: Self::num_f32(tag, "total_mobs").unwrap_or(d.total_mobs),
            simultaneous_mobs: Self::num_f32(tag, "simultaneous_mobs")
                .unwrap_or(d.simultaneous_mobs),
            total_mobs_added_per_player: Self::num_f32(tag, "total_mobs_added_per_player")
                .unwrap_or(d.total_mobs_added_per_player),
            simultaneous_mobs_added_per_player: Self::num_f32(
                tag,
                "simultaneous_mobs_added_per_player",
            )
            .unwrap_or(d.simultaneous_mobs_added_per_player),
            ticks_between_spawn: tag
                .get_int("ticks_between_spawn")
                .unwrap_or(d.ticks_between_spawn),
            spawn_potentials: Vec::new(),
            loot_tables_to_eject: Vec::new(),
            items_to_drop_when_ominous: tag
                .get_str("items_to_drop_when_ominous")
                .map(str::to_string)
                .unwrap_or(d.items_to_drop_when_ominous),
        };
        if let Some(list) = tag.get_list("spawn_potentials") {
            for entry in list.iter() {
                let Tag::Compound(e) = entry else { continue };
                let Some(Tag::Compound(data)) = e.get("data") else { continue };
                cfg.spawn_potentials.push(SpawnPotential {
                    data: SpawnData::read(data),
                    weight: e.get_int("weight").unwrap_or(1),
                });
            }
        } else {
            cfg.spawn_potentials = d.spawn_potentials;
        }
        if let Some(list) = tag.get_list("loot_tables_to_eject") {
            for entry in list.iter() {
                let Tag::Compound(e) = entry else { continue };
                if let Some(id) = e.get_str("data") {
                    cfg.loot_tables_to_eject
                        .push((id.to_string(), e.get_int("weight").unwrap_or(1)));
                }
            }
        } else {
            cfg.loot_tables_to_eject = d.loot_tables_to_eject;
        }
        cfg
    }

    /// `TrialSpawnerConfig.DIRECT_CODEC` encode (omitting fields at their
    /// defaults, like the optional-field codec does).
    pub fn to_nbt(&self) -> Compound {
        let d = Self::default();
        let mut c = Compound::new();
        if self.spawn_range != d.spawn_range {
            c.put_int("spawn_range", self.spawn_range);
        }
        if self.total_mobs != d.total_mobs {
            c.put_float("total_mobs", self.total_mobs);
        }
        if self.simultaneous_mobs != d.simultaneous_mobs {
            c.put_float("simultaneous_mobs", self.simultaneous_mobs);
        }
        if self.total_mobs_added_per_player != d.total_mobs_added_per_player {
            c.put_float("total_mobs_added_per_player", self.total_mobs_added_per_player);
        }
        if self.simultaneous_mobs_added_per_player != d.simultaneous_mobs_added_per_player {
            c.put_float(
                "simultaneous_mobs_added_per_player",
                self.simultaneous_mobs_added_per_player,
            );
        }
        if self.ticks_between_spawn != d.ticks_between_spawn {
            c.put_int("ticks_between_spawn", self.ticks_between_spawn);
        }
        if !self.spawn_potentials.is_empty() {
            let mut list = List::new();
            for p in &self.spawn_potentials {
                let mut e = Compound::new();
                e.insert("data", Tag::Compound(p.data.write()));
                e.put_int("weight", p.weight);
                list.push(Tag::Compound(e));
            }
            c.insert("spawn_potentials", Tag::List(list));
        }
        if self.loot_tables_to_eject != d.loot_tables_to_eject {
            let mut list = List::new();
            for (id, weight) in &self.loot_tables_to_eject {
                let mut e = Compound::new();
                e.put_str("data", id);
                e.put_int("weight", *weight);
                list.push(Tag::Compound(e));
            }
            c.insert("loot_tables_to_eject", Tag::List(list));
        }
        if self.items_to_drop_when_ominous != d.items_to_drop_when_ominous {
            c.put_str("items_to_drop_when_ominous", &self.items_to_drop_when_ominous);
        }
        c
    }

    /// `calculateTargetTotalMobs`.
    pub fn calculate_target_total_mobs(&self, additional_players: i32) -> i32 {
        (self.total_mobs + self.total_mobs_added_per_player * additional_players as f32).floor()
            as i32
    }

    /// `calculateTargetSimultaneousMobs`.
    pub fn calculate_target_simultaneous_mobs(&self, additional_players: i32) -> i32 {
        (self.simultaneous_mobs
            + self.simultaneous_mobs_added_per_player * additional_players as f32)
            .floor() as i32
    }

    /// `ticksBetweenItemSpawners` — constant 160.
    pub fn ticks_between_item_spawners(&self) -> i64 {
        160
    }

    /// `withSpawning`: same knobs, `spawnPotentials` replaced by a
    /// single entry for `type_name` (the spawn-egg override).
    pub fn with_spawning(&self, type_name: &str) -> Self {
        let mut data = SpawnData::default();
        data.set_entity_id(type_name);
        Self {
            spawn_range: self.spawn_range,
            total_mobs: self.total_mobs,
            simultaneous_mobs: self.simultaneous_mobs,
            total_mobs_added_per_player: self.total_mobs_added_per_player,
            simultaneous_mobs_added_per_player: self.simultaneous_mobs_added_per_player,
            ticks_between_spawn: self.ticks_between_spawn,
            spawn_potentials: vec![SpawnPotential { data, weight: 1 }],
            loot_tables_to_eject: self.loot_tables_to_eject.clone(),
            items_to_drop_when_ominous: self.items_to_drop_when_ominous.clone(),
        }
    }

    /// `ReloadableRegistries.getTrialSpawnerConfig` — the embedded
    /// `minecraft:trial_chamber/**` registry.
    pub fn config(id: &str) -> Option<&'static TrialSpawnerConfig> {
        static TABLE: LazyLock<FxHashMap<&'static str, TrialSpawnerConfig>> = LazyLock::new(|| {
            let mut m = FxHashMap::default();
            for (name, json) in configs_slice() {
                m.insert(*name, TrialSpawnerConfig::from_json(json));
            }
            m
        });
        TABLE.get(id)
    }

    /// Every runtime-loaded config id (tests + coverage).
    pub fn config_ids() -> impl Iterator<Item = &'static str> {
        configs_slice().iter().map(|(name, _)| *name)
    }
}

/// `Holder<TrialSpawnerConfig>` — either a registry reference (the block
/// entity NBT stores the id string) or `Holder.direct` (the inline compound
/// `overrideEntity` produces).
#[derive(Clone, Debug)]
pub enum ConfigRef {
    /// `Holder.Reference` — `"minecraft:trial_chamber/..."`.
    Table(String),
    /// `Holder.direct(config)`.
    Inline(Box<TrialSpawnerConfig>),
}

impl ConfigRef {
    pub fn value(&self) -> &TrialSpawnerConfig {
        static FALLBACK: LazyLock<TrialSpawnerConfig> = LazyLock::new(TrialSpawnerConfig::default);
        match self {
            Self::Table(id) => TrialSpawnerConfig::config(id).unwrap_or(&FALLBACK),
            Self::Inline(cfg) => cfg,
        }
    }

    fn read(tag: Option<&Tag>) -> Option<Self> {
        match tag? {
            Tag::String(id) => Some(Self::Table(id.clone())),
            Tag::Compound(c) => Some(Self::Inline(Box::new(TrialSpawnerConfig::from_nbt(c)))),
            _ => None,
        }
    }

    fn write(&self) -> Tag {
        match self {
            Self::Table(id) => Tag::String(id.clone()),
            Self::Inline(cfg) => Tag::Compound(cfg.to_nbt()),
        }
    }

    fn is_default(&self) -> bool {
        match self {
            Self::Table(_) => false,
            Self::Inline(cfg) => cfg.is_default(),
        }
    }
}

/// `TrialSpawnerStateData` — the
/// persisted half; `displayEntity`/`dispensing` are runtime caches and are
/// not stored.
#[derive(Clone, Debug, Default)]
pub struct TrialSpawnerData {
    pub detected_players: Vec<Uuid>,
    pub current_mobs: Vec<Uuid>,
    pub cooldown_ends_at: i64,
    pub next_mob_spawns_at: i64,
    pub total_mobs_spawned: i32,
    pub next_spawn_data: Option<SpawnData>,
    pub ejecting_loot_table: Option<String>,
    pub spin: f64,
    pub o_spin: f64,
    /// `TrialSpawnerStateData.dispensing`: the ominous item drops with
    /// their weights (`drop.getCount()`), built once from
    /// `itemsToDropWhenOminous` and cached until the spawner is reloaded.
    pub dispensing: Option<Vec<(mc_protocol::item::ItemStack, i32)>>,
}

impl TrialSpawnerData {
    /// `Packed.MAP_CODEC` decode into `self`.
    pub fn read(&mut self, tag: &Compound) {
        self.detected_players = read_uuid_list(tag.get_list("registered_players"));
        self.current_mobs = read_uuid_list(tag.get_list("current_mobs"));
        self.cooldown_ends_at = tag.get_long("cooldown_ends_at").unwrap_or(0);
        self.next_mob_spawns_at = tag.get_long("next_mob_spawns_at").unwrap_or(0);
        self.total_mobs_spawned = tag.get_int("total_mobs_spawned").unwrap_or(0).max(0);
        self.next_spawn_data = match tag.get("spawn_data") {
            Some(Tag::Compound(c)) => Some(SpawnData::read(c)),
            _ => None,
        };
        self.ejecting_loot_table = tag.get_str("ejecting_loot_table").map(str::to_string);
    }

    /// `Packed.MAP_CODEC` encode.
    pub fn write(&self, tag: &mut Compound) {
        for key in [
            "registered_players",
            "current_mobs",
            "cooldown_ends_at",
            "next_mob_spawns_at",
            "total_mobs_spawned",
            "spawn_data",
            "ejecting_loot_table",
        ] {
            tag.remove(key);
        }
        if !self.detected_players.is_empty() {
            tag.insert(
                "registered_players",
                Tag::List(uuid_list(&self.detected_players)),
            );
        }
        if !self.current_mobs.is_empty() {
            tag.insert("current_mobs", Tag::List(uuid_list(&self.current_mobs)));
        }
        if self.cooldown_ends_at != 0 {
            tag.put_long("cooldown_ends_at", self.cooldown_ends_at);
        }
        if self.next_mob_spawns_at != 0 {
            tag.put_long("next_mob_spawns_at", self.next_mob_spawns_at);
        }
        if self.total_mobs_spawned != 0 {
            tag.put_int("total_mobs_spawned", self.total_mobs_spawned);
        }
        if let Some(sd) = &self.next_spawn_data {
            tag.insert("spawn_data", Tag::Compound(sd.write()));
        }
        if let Some(id) = &self.ejecting_loot_table {
            tag.put_str("ejecting_loot_table", id);
        }
    }

    /// `getUpdateTag(state)`: the
    /// client packet carries `next_mob_spawns_at` only while ACTIVE plus the
    /// next `spawn_data`.
    pub fn update_tag(&self, state: TrialSpawnerState, tag: &mut Compound) {
        if state == TrialSpawnerState::Active {
            tag.put_long("next_mob_spawns_at", self.next_mob_spawns_at);
        }
        if let Some(sd) = &self.next_spawn_data {
            tag.insert("spawn_data", Tag::Compound(sd.write()));
        }
    }

    /// `TrialSpawnerStateData.reset`.
    pub fn reset(&mut self) {
        self.current_mobs.clear();
        self.next_spawn_data = None;
        self.reset_statistics();
    }

    /// `resetStatistics`.
    pub fn reset_statistics(&mut self) {
        self.detected_players.clear();
        self.total_mobs_spawned = 0;
        self.next_mob_spawns_at = 0;
        self.cooldown_ends_at = 0;
    }

    /// `hasMobToSpawn`.
    pub fn has_mob_to_spawn(
        &mut self,
        potentials: &[SpawnPotential],
        rng: &mut impl SpawnerRng,
    ) -> bool {
        let has_next = {
            let sd = self.get_or_create_next_spawn_data(potentials, rng);
            sd.entity_id().is_some()
        };
        has_next || !potentials.is_empty()
    }

    /// `hasFinishedSpawningAllMobs`.
    pub fn has_finished_spawning_all_mobs(
        &self,
        cfg: &TrialSpawnerConfig,
        additional_players: i32,
    ) -> bool {
        self.total_mobs_spawned >= cfg.calculate_target_total_mobs(additional_players)
    }

    /// `haveAllCurrentMobsDied`.
    pub fn have_all_current_mobs_died(&self) -> bool {
        self.current_mobs.is_empty()
    }

    /// `isReadyToSpawnNextMob`.
    pub fn is_ready_to_spawn_next_mob(
        &self,
        game_time: i64,
        cfg: &TrialSpawnerConfig,
        additional_players: i32,
    ) -> bool {
        game_time >= self.next_mob_spawns_at
            && (self.current_mobs.len() as i32)
                < cfg.calculate_target_simultaneous_mobs(additional_players)
    }

    /// `countAdditionalPlayers`: detected − 1, floored at 0.
    pub fn count_additional_players(&self) -> i32 {
        (self.detected_players.len() as i32 - 1).max(0)
    }

    /// `isReadyToOpenShutter`.
    pub fn is_ready_to_open_shutter(&self, game_time: i64, target_cooldown_length: i32) -> bool {
        let cooldown_started_at = self.cooldown_ends_at - target_cooldown_length as i64;
        game_time as f32 >= cooldown_started_at as f32 + DELAY_BEFORE_EJECT_AFTER_KILLING_LAST_MOB
    }

    /// `isReadyToEjectItems`.
    pub fn is_ready_to_eject_items(&self, game_time: i64, target_cooldown_length: i32) -> bool {
        let cooldown_started_at = self.cooldown_ends_at - target_cooldown_length as i64;
        (game_time - cooldown_started_at) as f32 % TIME_BETWEEN_EACH_EJECTION == 0.0
    }

    /// `isCooldownFinished`.
    pub fn is_cooldown_finished(&self, game_time: i64) -> bool {
        game_time >= self.cooldown_ends_at
    }

    /// `getOrCreateNextSpawnData`: the stored `spawn_data` when
    /// present, else a draw from the config's `spawn_potentials` (empty list
    /// → a fresh `SpawnData`); the draw advances the RNG (`markUpdated` is
    /// the caller's job).
    pub fn get_or_create_next_spawn_data(
        &mut self,
        potentials: &[SpawnPotential],
        rng: &mut impl SpawnerRng,
    ) -> &SpawnData {
        if self.next_spawn_data.is_none() {
            let drawn = if potentials.is_empty() {
                None
            } else {
                crate::spawner::draw_potential(potentials, rng)
            };
            self.next_spawn_data = Some(drawn.unwrap_or_default());
        }
        self.next_spawn_data.as_ref().unwrap()
    }
}

/// `TrialSpawner`: `FullConfig` + state data.
#[derive(Clone, Debug)]
pub struct TrialSpawner {
    pub normal_config: ConfigRef,
    pub ominous_config: ConfigRef,
    pub target_cooldown_length: i32,
    pub required_player_range: i32,
    pub data: TrialSpawnerData,
    pub is_ominous: bool,
}

impl Default for TrialSpawner {
    /// `FullConfig.DEFAULT`: both holders point
    /// at `TrialSpawnerConfig.DEFAULT` (a *direct* holder in vanilla).
    fn default() -> Self {
        let default = TrialSpawnerConfig::default();
        Self {
            normal_config: ConfigRef::Inline(Box::new(default.clone())),
            ominous_config: ConfigRef::Inline(Box::new(default)),
            target_cooldown_length: DEFAULT_TARGET_COOLDOWN_LENGTH,
            required_player_range: DEFAULT_PLAYER_SCAN_RANGE,
            data: TrialSpawnerData::default(),
            is_ominous: false,
        }
    }
}

impl TrialSpawner {
    pub fn active_config(&self) -> &TrialSpawnerConfig {
        if self.is_ominous {
            self.ominous_config.value()
        } else {
            self.normal_config.value()
        }
    }

    pub fn normal_config(&self) -> &TrialSpawnerConfig {
        self.normal_config.value()
    }

    pub fn ominous_config(&self) -> &TrialSpawnerConfig {
        self.ominous_config.value()
    }

    /// `TrialSpawner.load`: `FullConfig.MAP_CODEC` declares each config
    /// `optionalFieldOf(..., DEFAULT)` and the load `.orElse(FullConfig.DEFAULT)`, so an
    /// absent `normal_config`/`ominous_config` resets to the default config instead of keeping the old one.
    pub fn load_from_nbt(&mut self, nbt: &Compound) {
        self.data.read(nbt);
        let default_config = || ConfigRef::Inline(Box::new(TrialSpawnerConfig::default()));
        self.normal_config = ConfigRef::read(nbt.get("normal_config")).unwrap_or_else(default_config);
        self.ominous_config = ConfigRef::read(nbt.get("ominous_config")).unwrap_or_else(default_config);
        self.target_cooldown_length = nbt
            .get_int("target_cooldown_length")
            .unwrap_or(DEFAULT_TARGET_COOLDOWN_LENGTH);
        self.required_player_range = nbt
            .get_int("required_player_range")
            .unwrap_or(DEFAULT_PLAYER_SCAN_RANGE);
    }

    /// `TrialSpawner.store`.
    pub fn store_to_nbt(&self, nbt: &mut Compound) {
        self.data.write(nbt);
        for key in [
            "normal_config",
            "ominous_config",
            "target_cooldown_length",
            "required_player_range",
        ] {
            nbt.remove(key);
        }
        if !self.normal_config.is_default() {
            nbt.insert("normal_config", self.normal_config.write());
        }
        if !self.ominous_config.is_default() {
            nbt.insert("ominous_config", self.ominous_config.write());
        }
        if self.target_cooldown_length != DEFAULT_TARGET_COOLDOWN_LENGTH {
            nbt.put_int("target_cooldown_length", self.target_cooldown_length);
        }
        if self.required_player_range != DEFAULT_PLAYER_SCAN_RANGE {
            nbt.put_int("required_player_range", self.required_player_range);
        }
    }

    /// `SpawnerBlockEntity` update tag half: `data.getUpdateTag(state)` (the
    /// block-state `trial_spawner_state` value).
    pub fn update_tag(&self, state: TrialSpawnerState, nbt: &mut Compound) {
        self.data.update_tag(state, nbt);
    }

    /// `TrialSpawner.overrideEntityToSpawn`:
    /// both configs are replaced by `config.overrideEntity(type)` (an inline
    /// holder) and the data resets.
    pub fn override_entity_to_spawn(&mut self, type_name: &str) {
        let normal = self.normal_config.value().with_spawning(type_name);
        let ominous = self.ominous_config.value().with_spawning(type_name);
        self.normal_config = ConfigRef::Inline(Box::new(normal));
        self.ominous_config = ConfigRef::Inline(Box::new(ominous));
        self.data.reset();
    }
}

fn read_uuid_list(list: Option<&List>) -> Vec<Uuid> {
    let Some(list) = list else { return Vec::new() };
    let mut out = Vec::with_capacity(list.len());
    for tag in list.iter() {
        if let Tag::IntArray(a) = tag {
            if a.len() >= 4 {
                let hi = ((a[0] as u32 as u128) << 96)
                    | ((a[1] as u32 as u128) << 64)
                    | ((a[2] as u32 as u128) << 32)
                    | (a[3] as u32 as u128);
                out.push(Uuid::from_u128(hi));
            }
        }
    }
    out
}

fn uuid_list(ids: &[Uuid]) -> List {
    let mut list = List::new();
    for u in ids {
        let v = u.as_u128();
        list.push(Tag::IntArray(vec![
            (v >> 96) as u32 as i32,
            (v >> 64) as u32 as i32,
            (v >> 32) as u32 as i32,
            v as u32 as i32,
        ]));
    }
    list
}

/// `BlockPos.asLong` — the `tryDetectPlayers` throttle key.
pub fn packed_block_pos(pos: BlockPos) -> i64 {
    let x = (pos.x as i64) & 0x3ffffff;
    let y = (pos.y as i64) & 0xfff;
    let z = (pos.z as i64) & 0x3ffffff;
    (x << 38) | (z << 12) | y
}

/// `DynamicOps` JSON → NBT bridge for the embedded config documents
/// (`JsonOps` in vanilla); objects → compounds, arrays → lists, numbers →
/// `Int` when integral else `Double`.
fn json_to_nbt(value: &serde_json::Value) -> Tag {
    match value {
        serde_json::Value::Null => Tag::End,
        serde_json::Value::Bool(b) => Tag::Byte(*b as i8),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Tag::Int(i as i32)
            } else {
                Tag::Double(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => Tag::String(s.clone()),
        serde_json::Value::Array(a) => {
            let mut list = List::new();
            for v in a {
                list.push(json_to_nbt(v));
            }
            Tag::List(list)
        }
        serde_json::Value::Object(o) => {
            let mut c = Compound::new();
            for (k, v) in o {
                c.insert(k.clone(), json_to_nbt(v));
            }
            Tag::Compound(c)
        }
    }
}

impl World {
    /// `World.trial_spawners` lookup (`Level.getBlockEntity`).
    pub fn trial_spawner(&self, pos: BlockPos) -> Option<&TrialSpawner> {
        self.trial_spawners
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, t)| t)
    }

    pub fn trial_spawner_mut(&mut self, pos: BlockPos) -> Option<&mut TrialSpawner> {
        self.trial_spawners
            .iter_mut()
            .find(|(p, _)| *p == pos)
            .map(|(_, t)| t)
    }

    /// Scan a freshly loaded chunk for trial-spawner BEs
    /// (`register_spawners_in_chunk` sibling).
    pub fn register_trial_spawners_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id")
                            .is_some_and(|id| matches!(id, "minecraft:trial_spawner" | "trial_spawner"))
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.trial_spawners.iter().any(|(q, _)| *q == p) {
                continue;
            }
            let mut ts = TrialSpawner::default();
            ts.load_from_nbt(&tag);
            self.trial_spawners.push((p, ts));
        }
    }

    /// Persist + drop trial spawners whose chunk is about to unload.
    pub fn unload_trial_spawners_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, TrialSpawner)> = self
            .trial_spawners
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, t)| (*p, t.clone()))
            .collect();
        for (p, t) in &going {
            self.persist_trial_spawner(*p, t);
        }
        self.trial_spawners
            .retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Write the trial spawner state into its stored compound (`store_to_nbt`), creating
    /// `id` and the position when absent. Shared by the chunk-unload sweep and the
    /// autosave/shutdown persist.
    pub fn persist_trial_spawner(&mut self, pos: BlockPos, t: &TrialSpawner) {
        let mut nbt = self.block_entity(pos).cloned().unwrap_or_else(|| {
            let mut c = Compound::new();
            c.put_str("id", "minecraft:trial_spawner");
            c.put_int("x", pos.x);
            c.put_int("y", pos.y);
            c.put_int("z", pos.z);
            c
        });
        t.store_to_nbt(&mut nbt);
        self.set_block_entity(pos, nbt);
    }

    /// `sync_be_lists` arm for `minecraft:trial_spawner`.
    pub fn ensure_trial_spawner(&mut self, pos: BlockPos) {
        if self.trial_spawners.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let mut ts = TrialSpawner::default();
        if let Some(nbt) = self.block_entity(pos) {
            ts.load_from_nbt(nbt);
        }
        self.trial_spawners.push((pos, ts));
    }

    /// Discard the old BE.
    pub fn remove_trial_spawner(&mut self, pos: BlockPos) {
        self.trial_spawners.retain(|(p, _)| *p != pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_configs_parse() {
        let ids: Vec<&str> = TrialSpawnerConfig::config_ids().collect();
        assert_eq!(ids.len(), 28, "vanilla trial spawner configs");
        // `melee/zombie/normal` (
        // trial_spawner/trial_chamber/melee/zombie/normal.json`).
        let cfg = TrialSpawnerConfig::config("minecraft:trial_chamber/melee/zombie/normal")
            .expect("zombie normal config");
        assert_eq!(cfg.simultaneous_mobs, 3.0);
        assert_eq!(cfg.simultaneous_mobs_added_per_player, 0.5);
        assert_eq!(cfg.ticks_between_spawn, 20);
        assert_eq!(cfg.spawn_potentials.len(), 1);
        assert_eq!(
            cfg.spawn_potentials[0].data.entity_id(),
            Some("minecraft:zombie")
        );
        assert_eq!(cfg.spawn_potentials[0].weight, 1);
        // Builder defaults the JSON omits.
        assert_eq!(cfg.spawn_range, 4);
        assert_eq!(cfg.total_mobs, 6.0);
        assert_eq!(cfg.total_mobs_added_per_player, 2.0);
        assert_eq!(cfg.calculate_target_total_mobs(0), 6);
        assert_eq!(cfg.calculate_target_total_mobs(2), 10);
        assert_eq!(cfg.calculate_target_simultaneous_mobs(0), 3);
        assert_eq!(cfg.calculate_target_simultaneous_mobs(2), 4);

        // The ominous sibling carries the ejection tables and the equipment
        // payload on its spawn data.
        let om = TrialSpawnerConfig::config("minecraft:trial_chamber/melee/zombie/ominous")
            .expect("zombie ominous config");
        assert_eq!(om.loot_tables_to_eject.len(), 2);
        let table_ids: Vec<&str> = om
            .loot_tables_to_eject
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert!(table_ids.contains(&"minecraft:spawners/ominous/trial_chamber/key"));
        assert!(table_ids.contains(&"minecraft:spawners/ominous/trial_chamber/consumables"));
        assert!(
            om.spawn_potentials[0]
                .data
                .extra
                .get_compound("equipment")
                .is_some(),
            "ominous spawn data keeps the equipment payload"
        );
        // Breeze config (float arithmetic sanity).
        let breeze = TrialSpawnerConfig::config("minecraft:trial_chamber/breeze/normal")
            .expect("breeze normal config");
        assert_eq!(breeze.spawn_potentials[0].data.entity_id(), Some("minecraft:breeze"));
    }

    #[test]
    fn config_nbt_round_trips() {
        let cfg = TrialSpawnerConfig::config("minecraft:trial_chamber/melee/zombie/normal")
            .expect("zombie normal config")
            .clone();
        let tag = cfg.to_nbt();
        let back = TrialSpawnerConfig::from_nbt(&tag);
        assert_eq!(back.simultaneous_mobs, cfg.simultaneous_mobs);
        assert_eq!(back.simultaneous_mobs_added_per_player, cfg.simultaneous_mobs_added_per_player);
        assert_eq!(back.total_mobs, cfg.total_mobs);
        assert_eq!(back.total_mobs_added_per_player, cfg.total_mobs_added_per_player);
        assert_eq!(back.ticks_between_spawn, cfg.ticks_between_spawn);
        assert_eq!(back.spawn_range, cfg.spawn_range);
        assert_eq!(back.spawn_potentials.len(), 1);
        assert_eq!(
            back.spawn_potentials[0].data.entity_id(),
            Some("minecraft:zombie")
        );
    }

    #[test]
    fn state_names_round_trip() {
        for s in [
            TrialSpawnerState::Inactive,
            TrialSpawnerState::WaitingForPlayers,
            TrialSpawnerState::Active,
            TrialSpawnerState::WaitingForRewardEjection,
            TrialSpawnerState::EjectingReward,
            TrialSpawnerState::Cooldown,
        ] {
            assert_eq!(TrialSpawnerState::from_name(s.name()), Some(s));
        }
        assert_eq!(TrialSpawnerState::from_name("nope"), None);
        assert_eq!(TrialSpawnerState::Active.light_level(), 8);
        assert_eq!(TrialSpawnerState::Cooldown.light_level(), 0);
        assert!(TrialSpawnerState::WaitingForPlayers.has_spinning_mob());
        assert!(!TrialSpawnerState::Cooldown.has_spinning_mob());
        assert!(TrialSpawnerState::Active.is_capable_of_spawning());
        assert!(!TrialSpawnerState::EjectingReward.is_capable_of_spawning());
    }

    #[test]
    fn data_and_spawner_nbt_round_trip() {
        let u1 = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
        let u2 = Uuid::from_u128(0x0fed_cba9_8765_4321_0fed_cba9_8765_4321);
        let mut ts = TrialSpawner::default();
        ts.normal_config = ConfigRef::Table("minecraft:trial_chamber/small_melee/slime/normal".into());
        ts.target_cooldown_length = 1234;
        ts.required_player_range = 9;
        ts.data.detected_players = vec![u1];
        ts.data.current_mobs = vec![u2];
        ts.data.cooldown_ends_at = 5;
        ts.data.next_mob_spawns_at = 6;
        ts.data.total_mobs_spawned = 2;
        ts.data.ejecting_loot_table = Some("minecraft:spawners/ominous/trial_chamber/key".into());
        let mut sd = SpawnData::default();
        sd.set_entity_id("minecraft:slime");
        ts.data.next_spawn_data = Some(sd);

        let mut nbt = Compound::new();
        nbt.put_str("id", "minecraft:trial_spawner");
        ts.store_to_nbt(&mut nbt);

        let mut back = TrialSpawner::default();
        back.load_from_nbt(&nbt);
        assert_eq!(back.target_cooldown_length, 1234);
        assert_eq!(back.required_player_range, 9);
        assert_eq!(back.data.detected_players, vec![u1]);
        assert_eq!(back.data.current_mobs, vec![u2]);
        assert_eq!(back.data.cooldown_ends_at, 5);
        assert_eq!(back.data.next_mob_spawns_at, 6);
        assert_eq!(back.data.total_mobs_spawned, 2);
        assert_eq!(
            back.data.ejecting_loot_table.as_deref(),
            Some("minecraft:spawners/ominous/trial_chamber/key")
        );
        assert_eq!(
            back.data.next_spawn_data.as_ref().and_then(|d| d.entity_id()),
            Some("minecraft:slime")
        );
        match &back.normal_config {
            ConfigRef::Table(id) => {
                assert_eq!(id, "minecraft:trial_chamber/small_melee/slime/normal")
            }
            other => panic!("expected a table config, got {other:?}"),
        }

        // The client update tag carries `next_mob_spawns_at` only in ACTIVE
        // plus the next spawn data.
        let mut update = Compound::new();
        ts.data.update_tag(TrialSpawnerState::Active, &mut update);
        assert_eq!(update.get_long("next_mob_spawns_at"), Some(6));
        assert!(update.get_compound("spawn_data").is_some());
        let mut idle = Compound::new();
        ts.data.update_tag(TrialSpawnerState::Inactive, &mut idle);
        assert_eq!(idle.get_long("next_mob_spawns_at"), None);
        assert!(idle.get_compound("spawn_data").is_some());

        // `overrideEntityToSpawn` (spawn egg) replaces both configs inline
        // with the same knobs and resets the data.
        let before = ts.normal_config().simultaneous_mobs;
        ts.override_entity_to_spawn("minecraft:cave_spider");
        assert_eq!(ts.normal_config().simultaneous_mobs, before);
        assert_eq!(
            ts.normal_config().spawn_potentials[0].data.entity_id(),
            Some("minecraft:cave_spider")
        );
        assert!(ts.data.next_spawn_data.is_none());
        assert!(ts.data.detected_players.is_empty());
    }
}
