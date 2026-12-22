//! Two `SavedData` files 26.2 keeps OUTSIDE `level.dat`: the server-wide
//! `<world>/data/minecraft/world_clocks.dat` and the per-dimension
//! `<world>/dimensions/<ns>/<path>/data/minecraft/chunk_tickets.dat`.
//!
//! * `ServerClockManager.TYPE` (`world/clock/ServerClockManager`,
//!   id `minecraft:world_clocks`) lives in the SERVER-WIDE store:
//!   `MinecraftServer` resolves it through `getDataStorage()`, which
//!   `MinecraftServer` roots at `LevelResource.DATA` (`<world>/data`).
//!   Its codec is `PackedClockStates.CODEC` (`PackedClockStates`), an
//!   `unboundedMap(WorldClock, ClockState)` — the clock ids are the map keys
//!   directly, with no wrapper compound. `ClockState.CODEC`
//!   (`ClockState`) is `total_ticks` plus three `optionalFieldOf`
//!   fields, which DFU leaves out when they equal their default. A vanilla
//!   save (`.vanilla/oracle/world/data/minecraft/world_clocks.dat`) is
//!   `{data: {"minecraft:overworld": {total_ticks}, "minecraft:the_end":
//!   {total_ticks}}, DataVersion}`: `packState` (`ServerClockManager`)
//!   writes EVERY registered clock (`WorldClocks`).
//! * `TicketStorage.TYPE` (`world/level/TicketStorage`) lives in
//!   the LEVEL's store, `ServerChunkCache`
//!   (`levelStorage.getDimensionPath(dimension).resolve("data")`), and
//!   `DimensionType.getStorageFolder` (`DimensionType`) puts every
//!   dimension, the overworld included, under `<world>/dimensions/<ns>/<path>`.
//!   Its codec (`TicketStorage`) is `{tickets: [{chunk_pos, type,
//!   level, ticks_left}]}`, with `ChunkPos.CODEC` an `[x, z]` INT ARRAY
//!   (`ChunkPos`), `ticks_left` optional with default 0
//!   (`Ticket`) and `tickets` optional with default `[]`, so an empty
//!   store is `{data: {}}` (every dimension of the oracle world has one).
//!
//! Both use `SavedDataStorage`'s `{data: <codec>, DataVersion: <int>}`
//! wrapper, exactly like `game_rules.dat`.

use std::path::Path;

use mc_data::math::ChunkPos;
use mc_nbt::{Compound, Tag};
use rustc_hash::FxHashSet;

/// `Identifier.withDefaultNamespace("world_clocks")`, relative to the world
/// root (the server-wide store over `LevelResource.DATA`).
pub const WORLD_CLOCKS_FILE: &str = "data/minecraft/world_clocks.dat";
/// `Identifier.withDefaultNamespace("chunk_tickets")`, relative to a level's
/// own `data/` folder (`ServerChunkCache`).
pub const CHUNK_TICKETS_FILE: &str = "minecraft/chunk_tickets.dat";

/// `WorldClocks.OVERWORLD` (`WorldClocks`), the key `DayTimeToClockFix`
/// writes (`DayTimeToClockFix`).
pub const OVERWORLD_CLOCK: &str = "minecraft:overworld";
/// `WorldClocks.THE_END` (`WorldClocks`).
pub const THE_END_CLOCK: &str = "minecraft:the_end";

/// The schema `DayTimeToClockFix` is registered on
/// (`DataFixers`): a `level.dat` older than this still carries
/// `DayTime` and has no `world_clocks`.
pub const DAY_TIME_TO_CLOCK_VERSION: i32 = 4766;

/// `ClockRun`: the advance state a `ServerClockInstance` keeps beside its total
/// (`ServerClockManager`): `partialTick`, `rate` and `paused`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockRun {
    pub partial_tick: f32,
    pub rate: f32,
    pub paused: bool,
}

impl Default for ClockRun {
    /// A fresh `ServerClockInstance`: `rate = 1.0F`, unpaused, no partial tick.
    fn default() -> Self {
        Self { partial_tick: 0.0, rate: 1.0, paused: false }
    }
}

/// `ClockState` (`ClockState`): one clock's packed state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockState {
    pub total_ticks: i64,
    pub run: ClockRun,
}

impl ClockState {
    /// A clock at `total_ticks` with the default run state.
    pub fn at(total_ticks: i64) -> Self {
        Self { total_ticks, run: ClockRun::default() }
    }
}

/// The two clocks of 26.2's built-in `WORLD_CLOCK` registry (`WorldClocks`), as packed states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldClocks {
    pub overworld: ClockState,
    pub the_end: ClockState,
}

impl WorldClocks {
    /// Both clocks at the default run state, with the given totals.
    pub fn at(overworld: i64, the_end: i64) -> Self {
        Self { overworld: ClockState::at(overworld), the_end: ClockState::at(the_end) }
    }
}

/// `ClockState.CODEC` (`ClockState`): `total_ticks` is required; `partial_tick` (0.0),
/// `rate` (1.0) and `paused` (false) are `optionalFieldOf` defaults, which are not written.
fn clock_to_nbt(clock: ClockState) -> Compound {
    let mut c = Compound::new();
    c.insert("total_ticks", Tag::Long(clock.total_ticks));
    if clock.run.partial_tick != 0.0 {
        c.put_float("partial_tick", clock.run.partial_tick);
    }
    if clock.run.rate != 1.0 {
        c.put_float("rate", clock.run.rate);
    }
    if clock.run.paused {
        c.put_bool("paused", true);
    }
    c
}

/// One clock out of the map. A clock it lacks is a fresh `ClockInstance` (`ServerClockManager.init`
/// builds one per registry entry and only then loads the packed states).
fn clock_from_nbt(map: &Compound, key: &str) -> ClockState {
    let Some(c) = map.get_compound(key) else {
        return ClockState::at(0);
    };
    ClockState {
        total_ticks: c.get("total_ticks").and_then(|t| t.as_f64()).map(|v| v as i64).unwrap_or(0),
        run: ClockRun {
            partial_tick: c.get_float("partial_tick").unwrap_or(0.0),
            rate: c.get_float("rate").unwrap_or(1.0),
            paused: c.get_byte("paused").is_some_and(|b| b != 0),
        },
    }
}

/// `PackedClockStates.CODEC`'s map: one entry per registered clock.
#[cfg(test)]
fn clocks_to_nbt(clocks: WorldClocks) -> Compound {
    let mut map = Compound::new();
    map.insert(OVERWORLD_CLOCK, Tag::Compound(clock_to_nbt(clocks.overworld)));
    map.insert(THE_END_CLOCK, Tag::Compound(clock_to_nbt(clocks.the_end)));
    map
}

/// The map back (see [`clock_from_nbt`] for a clock it lacks).
fn clocks_from_nbt(map: &Compound) -> WorldClocks {
    WorldClocks {
        overworld: clock_from_nbt(map, OVERWORLD_CLOCK),
        the_end: clock_from_nbt(map, THE_END_CLOCK),
    }
}

/// Read `<world>/data/minecraft/world_clocks.dat`; `None` when it is absent
/// or unreadable. An existing file that cannot be read is warned about:
/// the next save cannot preserve its unknown clocks (see
/// [`save_world_clocks`]), and that loss must not be silent.
pub fn read_world_clocks(world_dir: &Path) -> Option<WorldClocks> {
    let path = world_dir.join(WORLD_CLOCKS_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("world_clocks: {} unreadable: {e}", path.display());
            return None;
        }
    };
    let (_name, root) = match mc_nbt::read_gzip_named(&bytes) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!("world_clocks: {} undecodable: {e}", path.display());
            return None;
        }
    };
    Some(clocks_from_nbt(root.get_compound("data")?))
}

/// The stored clock map with the two modeled clocks refreshed: clocks this
/// build does not model (datapack-registered clocks, a newer build's
/// clocks) and unknown fields inside a modeled clock's compound survive a
/// save verbatim, exactly like `level.dat`'s foreign keys.
fn merge_clock_map(existing: Option<Compound>, clocks: WorldClocks) -> Compound {
    let mut map = existing.unwrap_or_default();
    for (key, state) in [(OVERWORLD_CLOCK, clocks.overworld), (THE_END_CLOCK, clocks.the_end)] {
        let modeled = clock_to_nbt(state);
        if map.get(key).is_some() && map.get_compound(key).is_none() {
            tracing::warn!("world_clocks: clock '{key}' is not a compound; replacing it with the modeled state");
        }
        match map.get_compound_mut(key) {
            Some(existing_clock) => {
                for modeled_key in ["total_ticks", "partial_tick", "rate", "paused"] {
                    existing_clock.remove(modeled_key);
                }
                for (k, v) in modeled.iter() {
                    existing_clock.insert(k, v.clone());
                }
            }
            None => {
                map.insert(key, Tag::Compound(modeled));
            }
        }
    }
    map
}

/// The existing `world_clocks.dat` clock map for the merge in
/// [`save_world_clocks`]: `None` when the file is absent (a fresh world) or
/// unreadable (warned — its unknown clocks are then lost on this save).
fn existing_clock_map(path: &Path) -> Option<Compound> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("world_clocks: {} unreadable, unknown clocks cannot be preserved: {e}", path.display());
            return None;
        }
    };
    let (_name, root) = match mc_nbt::read_gzip_named(&bytes) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!("world_clocks: {} undecodable, unknown clocks cannot be preserved: {e}", path.display());
            return None;
        }
    };
    root.get_compound("data").cloned()
}

/// Write `<world>/data/minecraft/world_clocks.dat`. The merge with the
/// stored file (which keeps unmodeled clocks) runs on the fs-writer, like
/// `level.dat`'s read-modify-write.
pub fn save_world_clocks(world_dir: &Path, clocks: WorldClocks) {
    let path = world_dir.join(WORLD_CLOCKS_FILE);
    crate::fswriter::submit(move || {
        let mut root = Compound::new();
        root.insert("data", Tag::Compound(merge_clock_map(existing_clock_map(&path), clocks)));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        let bytes = match mc_nbt::write_gzip_named("", &root) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("world_clocks: encode failed: {e}");
                return;
            }
        };
        crate::fswriter::write_atomic_now(&path, &bytes, "world_clocks");
    });
}

/// The clocks of a world with no `world_clocks.dat`, from its `level.dat`
/// `Data` compound — what vanilla's upgrade path leaves in the file:
///
/// * a `Data.world_clocks` map (`DataVersion` 4766..4771, after
///   `DayTimeToClockFix` but before `LevelDatToSavedDataFileFix` moved it out,
///   `LevelDatToSavedDataFileFix`) is the packed clock map itself;
/// * a `level.dat` older than [`DAY_TIME_TO_CLOCK_VERSION`], or one that still
///   carries `DayTime`, gets `DayTimeToClockFix` (`DayTimeToClockFix`):
///   the overworld clock at `DayTime`, else `Time`, else 0. Worlds saved by
///   earlier builds of this server carry `DayTime` under a current
///   `DataVersion`; they take this branch too rather than losing the hour;
/// * otherwise no clock was ever saved, and `computeIfAbsent` hands
///   `ServerClockManager` an empty map (`ServerClockManager`): every
///   clock at 0.
pub fn clocks_from_level_dat(data: &Compound) -> WorldClocks {
    if let Some(map) = data.get_compound("world_clocks") {
        return clocks_from_nbt(map);
    }
    let version = data.get_int("DataVersion").unwrap_or(0);
    if data.get("DayTime").is_some() || version < DAY_TIME_TO_CLOCK_VERSION {
        let game_time = data.get("Time").and_then(|t| t.as_f64()).unwrap_or(0.0) as i64;
        let day_time = data.get("DayTime").and_then(|t| t.as_f64()).map(|v| v as i64).unwrap_or(game_time);
        return WorldClocks::at(day_time, 0);
    }
    WorldClocks::at(0, 0)
}

/// `ReenableSpectatorsGenerateChunksInHardcoreWorldsFileFix`'s schema (`DataFixers`).
/// `FileFixerUpper.requiresFileFixing` runs the file fixes only on a world below the newest one
/// (`FileFixerUpper`), so a 26.3 world is read as stored.
pub const REENABLE_SPECTATORS_VERSION: i32 = 4899;

/// `LevelDatToSavedDataPreparationFix`'s schema (`DataFixers`): a `level.dat` below this
/// still carries the five weather fields at its root.
const KEY_LEVEL_DAT_PREPARATION: i32 = 4771;

/// `LevelDatToSavedDataPreparationFix.fixWeatherData` plus the `weather_data`
/// extraction of `LevelDatToSavedDataFileFix`: a pre-4771 `level.dat` keeps the five
/// weather fields at its root, and vanilla moves them into
/// `<world>/data/minecraft/weather.dat`. This port reads weather from that file only
/// (`weather::load`), so it is seeded here, at world open, before the server loads it.
///
/// Only when the file does not exist: the in-place renames of the preparation fix are NOT applied
/// (see the `mc-world` datafix module table), so the level.dat keys stay and a re-run on every
/// boot would overwrite the live weather state with the stale level.dat values.
pub fn seed_weather_from_level_dat(world_dir: &Path, data: &Compound, from: i32) {
    if from >= KEY_LEVEL_DAT_PREPARATION {
        return;
    }
    let path = crate::weather::saved_data_path(world_dir);
    if path.exists() {
        return;
    }
    let weather = crate::state::WeatherData {
        clear_weather_time: data.get_int("clearWeatherTime").unwrap_or(0),
        rain_time: data.get_int("rainTime").unwrap_or(0),
        thunder_time: data.get_int("thunderTime").unwrap_or(0),
        raining: data.get_bool("raining").unwrap_or(false),
        thundering: data.get_bool("thundering").unwrap_or(false),
    };
    let root = crate::weather::to_file_root(&weather);
    // Written synchronously: the server loads `weather.dat` right after the level opens.
    write_wrapped_now(&path, &root, "weather");
}

/// `LevelDatToSavedDataFileFix`'s schema (`DataFixers`): below it the game rules still live in
/// `level.dat` and the file fix moves them to `data/minecraft/game_rules.dat`.
const KEY_LEVEL_DAT_FILE_FIX: i32 = 4772;

/// The `game_rules` extraction of `LevelDatToSavedDataFileFix`, preceded by `GameRuleRegistryFix` (4658)
/// for a `level.dat` below that version. A 4658..4771 `level.dat` carries `game_rules` keyed by registry id; an
/// older one carries the string-valued `GameRules` map, which [`crate::gamerules::registry_fix`] converts (this is
/// where a legacy `doFireTick=false` becomes `fire_spread_radius_around_player = 0`). The port reads game rules
/// from `game_rules.dat` only (`gamerules::load_file`), so the file is seeded here, at world open, before the
/// server loads it.
///
/// Only when the file does not exist and only below [`KEY_LEVEL_DAT_FILE_FIX`]: the level.dat keys stay in place
/// (see the `mc-world` datafix module table), so a re-run on every boot would overwrite the live rules.
pub fn seed_game_rules_from_level_dat(world_dir: &Path, data: &Compound, from: i32) {
    if from >= KEY_LEVEL_DAT_FILE_FIX {
        return;
    }
    let path = world_dir.join(crate::gamerules::SAVED_FILE);
    if path.exists() {
        return;
    }
    let rules = match (data.get_compound("game_rules"), data.get_compound("GameRules")) {
        (Some(current), _) => current.clone(),
        (None, Some(legacy)) => crate::gamerules::registry_fix(legacy),
        (None, None) => return,
    };
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(rules));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    // Written synchronously: the server loads `game_rules.dat` right after the level opens.
    write_wrapped_now(&path, &root, "game_rules");
}

/// `minecraft:spectators_generate_chunks` (`GameRules`), the rule the 4899 fixer sets.
const SPECTATORS_GENERATE_CHUNKS: &str = "minecraft:spectators_generate_chunks";

/// `ReenableSpectatorsGenerateChunksInHardcoreWorldsFileFix`: a world that was ever
/// loaded in singleplayer (`singleplayer_uuid`, which `LevelDatToSavedDataFileFix` extracts from the
/// legacy `Player` compound) and is hardcore gets `minecraft:spectators_generate_chunks` back to
/// true in its `game_rules.dat`. Only below [`REENABLE_SPECTATORS_VERSION`]: at or above it
/// vanilla has already run the fix. A missing, unreadable or `data`-less `game_rules.dat` is left
/// alone, as vanilla's `read().ifPresent(...)` does not create one.
pub fn reenable_spectators_generate_chunks(world_dir: &Path, data: &Compound, from: i32) {
    if from >= REENABLE_SPECTATORS_VERSION || data.get("singleplayer_uuid").is_none() {
        return;
    }
    let hardcore = data
        .get_compound("difficulty_settings")
        .and_then(|d| d.get_bool("hardcore"))
        .unwrap_or(false);
    if !hardcore {
        return;
    }
    let path = world_dir.join(crate::gamerules::SAVED_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let Ok(raw) = crate::state::decompress_gzip(&bytes) else {
        return;
    };
    let Ok((_name, mut root)) = mc_nbt::read_named(&raw) else {
        return;
    };
    let Some(rules) = root.get_compound_mut("data") else {
        return;
    };
    rules.put_byte(SPECTATORS_GENERATE_CHUNKS, 1);
    // Written synchronously: the server loads `game_rules.dat` right after the level opens
    // (`MinecraftServer` boot), so a queued write could lose the race.
    write_wrapped_now(&path, &root, "game_rules");
}

/// [`write_wrapped`], but on the calling thread (see [`reenable_spectators_generate_chunks`]).
fn write_wrapped_now(path: &Path, root: &Compound, what: &'static str) {
    let bytes = match mc_nbt::write_gzip_named("", root) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("{what}: encode failed: {e}");
            return;
        }
    };
    let Some(parent) = path.parent() else { return };
    let _ = std::fs::create_dir_all(parent);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, path)) {
        tracing::warn!("{what}: write {} failed: {e}", path.display());
    }
}

/// `TicketType.FORCED`'s registered name (`TicketType`), the ticket
/// `/forceload` creates.
pub const TICKET_FORCED: &str = "minecraft:forced";

/// The level a FORCED ticket is created at: `ChunkMap.FORCED_TICKET_LEVEL` =
/// `ChunkLevel.byStatus(FullChunkStatus.ENTITY_TICKING)` (`ChunkMap`)
/// = 31.
pub const FORCED_TICKET_LEVEL: i32 = 31;

/// Read a level's `data/minecraft/chunk_tickets.dat` into its forced-chunk
/// set.
///
/// Only FORCED tickets are reconstructed: the port's other persistent ticket
/// (`PORTAL`, `TicketType`, flags 15) is rebuilt by its own mechanic,
/// so any other type is skipped rather than guessed at. Skipped entries
/// are NOT discarded from the file: the next [`save_chunk_tickets`] writes
/// every non-FORCED entry back verbatim (a vanilla boot of the same world
/// honors them), and the skip is warned about here so the split between
/// "reconstructed" and "preserved on disk" is never silent.
pub fn read_chunk_tickets(level_data_dir: &Path) -> FxHashSet<ChunkPos> {
    let mut out = FxHashSet::default();
    let path = level_data_dir.join(CHUNK_TICKETS_FILE);
    let Ok(bytes) = std::fs::read(&path) else { return out };
    let Ok((_name, root)) = mc_nbt::read_gzip_named(&bytes) else {
        tracing::warn!("chunk_tickets: {} unreadable", path.display());
        return out;
    };
    let Some(data) = root.get_compound("data") else { return out };
    let Some(Tag::List(list)) = data.get("tickets") else { return out };
    let mut skipped_other_type = 0usize;
    let mut malformed = 0usize;
    for t in &list.0 {
        let Tag::Compound(entry) = t else {
            malformed += 1;
            continue;
        };
        if entry.get_str("type") != Some(TICKET_FORCED) {
            skipped_other_type += 1;
            continue;
        }
        // `Util.fixedSize(input, 2)`: anything but two ints fails the entry.
        let Some(&[x, z]) = entry.get_int_array("chunk_pos") else {
            malformed += 1;
            continue;
        };
        out.insert(ChunkPos::new(x, z));
    }
    if skipped_other_type > 0 || malformed > 0 {
        tracing::warn!(
            "chunk_tickets: {} not reconstructed ({skipped_other_type} non-forced preserved verbatim on the next save, {malformed} malformed dropped)",
            path.display()
        );
    }
    out
}

/// The stored tickets this build does not reconstruct (every entry whose
/// `type` is not FORCED), kept verbatim for the next save — see
/// [`read_chunk_tickets`]. An unreadable existing file warns: its
/// preserved entries are then lost on this save.
fn preserved_chunk_tickets(path: &Path) -> Vec<Tag> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!("chunk_tickets: {} unreadable, non-forced tickets cannot be preserved: {e}", path.display());
            return Vec::new();
        }
    };
    let (_name, root) = match mc_nbt::read_gzip_named(&bytes) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!("chunk_tickets: {} undecodable, non-forced tickets cannot be preserved: {e}", path.display());
            return Vec::new();
        }
    };
    let Some(list) = root.get_compound("data").and_then(|d| d.get("tickets")) else {
        return Vec::new();
    };
    let Tag::List(list) = list else { return Vec::new() };
    let mut malformed = 0usize;
    let mut preserved = Vec::new();
    for t in &list.0 {
        match t {
            Tag::Compound(entry) if entry.get_str("type") != Some(TICKET_FORCED) => {
                preserved.push(t.clone());
            }
            Tag::Compound(_) => {}
            _ => malformed += 1,
        }
    }
    if malformed > 0 {
        tracing::warn!("chunk_tickets: {} discarded {malformed} malformed ticket entries on save", path.display());
    }
    preserved
}

/// Write a level's `data/minecraft/chunk_tickets.dat` from its forced-chunk
/// set, carrying every non-FORCED ticket already on disk over verbatim
/// (see [`read_chunk_tickets`]). An empty result is still written, as
/// `{data: {}}`: the `tickets` list is an `optionalFieldOf` with an empty
/// default (`TicketStorage`).
pub fn save_chunk_tickets(level_data_dir: &Path, forced: &FxHashSet<ChunkPos>) {
    let path = level_data_dir.join(CHUNK_TICKETS_FILE);
    let mut tickets = preserved_chunk_tickets(&path);
    if !forced.is_empty() {
        let mut sorted: Vec<&ChunkPos> = forced.iter().collect();
        sorted.sort_unstable_by_key(|c| (c.x, c.z));
        for c in sorted {
            let mut entry = Compound::new();
            entry.insert("chunk_pos", Tag::IntArray(vec![c.x, c.z]));
            entry.insert("type", Tag::String(TICKET_FORCED.to_string()));
            entry.put_int("level", FORCED_TICKET_LEVEL);
            // FORCED's timeout is 0 (`TicketType`), and `ticks_left`
            // 0 is the codec default, so it is not written.
            tickets.push(Tag::Compound(entry));
        }
    }
    let mut data = Compound::new();
    if !tickets.is_empty() {
        data.insert("tickets", Tag::List(mc_nbt::List(tickets)));
    }
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(data));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    write_wrapped(&path, &root, "chunk_tickets");
}

fn write_wrapped(path: &Path, root: &Compound, what: &'static str) {
    let bytes = match mc_nbt::write_gzip_named("", root) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("{what}: encode failed: {e}");
            return;
        }
    };
    crate::fswriter::write_atomic(path.to_path_buf(), bytes, what);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level_dat(version: i32) -> Compound {
        let mut c = Compound::new();
        c.put_int("DataVersion", version);
        c
    }

    /// `PackedClockStates.CODEC` is the clock map itself, and the default
    /// optional fields are left out: the oracle's own file is
    /// `{"minecraft:overworld": {total_ticks}, "minecraft:the_end": {total_ticks}}`.
    #[test]
    fn the_clock_map_has_vanilla_shape() {
        let map = clocks_to_nbt(WorldClocks::at(6000, 42));
        assert!(map.get("clocks").is_none(), "no wrapper compound");
        let ow = map.get_compound(OVERWORLD_CLOCK).expect("overworld clock");
        assert_eq!(ow.get_long("total_ticks"), Some(6000));
        for absent in ["partial_tick", "rate", "paused"] {
            assert!(ow.get(absent).is_none(), "{absent} stays at the codec default");
        }
        let end = map.get_compound(THE_END_CLOCK).expect("end clock");
        assert_eq!(end.get_long("total_ticks"), Some(42), "every registered clock is written");
        assert_eq!(clocks_from_nbt(&map), WorldClocks::at(6000, 42));
    }

    /// `ClockState.CODEC` (`ClockState`): a paused clock, a non-default rate and a partial
    /// tick are written under their keys and read back.
    #[test]
    fn the_clock_run_state_round_trips() {
        let clocks = WorldClocks {
            overworld: ClockState { total_ticks: 6000, run: ClockRun { partial_tick: 0.5, rate: 2.0, paused: true } },
            the_end: ClockState::at(7),
        };
        let map = clocks_to_nbt(clocks);
        let ow = map.get_compound(OVERWORLD_CLOCK).expect("overworld clock");
        assert_eq!(ow.get_float("rate"), Some(2.0));
        assert_eq!(ow.get_float("partial_tick"), Some(0.5));
        assert_eq!(clocks_from_nbt(&map), clocks);
    }

    /// `DayTimeToClockFix`: `total_ticks` comes from `DayTime`,
    /// falling back to `Time`, then 0 — for a `level.dat` older than schema
    /// 4766.
    #[test]
    fn a_pre_4766_level_dat_gets_day_time_to_clock_fix() {
        let mut ld = level_dat(4700);
        ld.insert("Time", Tag::Long(500));
        ld.insert("DayTime", Tag::Long(6000));
        assert_eq!(clocks_from_level_dat(&ld).overworld.total_ticks, 6000);

        let mut only_time = level_dat(4700);
        only_time.insert("Time", Tag::Long(700));
        assert_eq!(clocks_from_level_dat(&only_time).overworld.total_ticks, 700);

        assert_eq!(clocks_from_level_dat(&level_dat(4700)).overworld.total_ticks, 0);
    }

    /// Between schemas 4766 and 4772 the fixed clock map sits in `level.dat`
    /// as `world_clocks` (`LevelDatToSavedDataFileFix` moves it out).
    #[test]
    fn a_level_dat_world_clocks_map_is_the_clock_state() {
        let mut ld = level_dat(4770);
        ld.insert("Time", Tag::Long(900));
        ld.insert("world_clocks", Tag::Compound(clocks_to_nbt(WorldClocks::at(1234, 5))));
        assert_eq!(clocks_from_level_dat(&ld), WorldClocks::at(1234, 5));
    }

    /// A current `level.dat` without any clock: `Time` is the world AGE
    /// (`PrimaryLevelData`), not a clock, and the empty
    /// `PackedClockStates` starts every clock at 0.
    #[test]
    fn a_current_level_dat_without_a_clock_starts_at_zero() {
        let mut ld = level_dat(mc_data::DATA_VERSION);
        ld.insert("Time", Tag::Long(777));
        assert_eq!(clocks_from_level_dat(&ld), WorldClocks::at(0, 0));
    }

    /// `ChunkPos.CODEC` is an `[x, z]` int array and `ticks_left` 0 is left
    /// out (the oracle's `chunk_tickets.dat` entries are `{chunk_pos: [I; x, z],
    /// level: 31, type: "minecraft:forced"}`); an empty store is `{data: {}}`.
    #[test]
    fn chunk_tickets_have_vanilla_shape_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("beichen-tickets-{}", std::process::id()));
        let mut forced = FxHashSet::default();
        forced.insert(ChunkPos::new(3, -7));
        save_chunk_tickets(&dir, &forced);
        crate::fswriter::drain();
        let bytes = std::fs::read(dir.join(CHUNK_TICKETS_FILE)).expect("file");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).expect("nbt");
        let Some(Tag::List(list)) = root.get_compound("data").and_then(|d| d.get("tickets")) else {
            panic!("tickets list");
        };
        let Some(Tag::Compound(entry)) = list.0.first() else { panic!("one entry") };
        assert_eq!(entry.get_int_array("chunk_pos"), Some(&[3, -7][..]));
        assert_eq!(entry.get_int("level"), Some(31));
        assert_eq!(entry.get_str("type"), Some(TICKET_FORCED));
        assert!(entry.get("ticks_left").is_none());
        assert_eq!(read_chunk_tickets(&dir), forced);

        save_chunk_tickets(&dir, &FxHashSet::default());
        crate::fswriter::drain();
        let bytes = std::fs::read(dir.join(CHUNK_TICKETS_FILE)).expect("empty store still written");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).expect("nbt");
        assert!(root.get_compound("data").expect("data").is_empty(), "empty store is {{data: {{}}}}");
        assert!(read_chunk_tickets(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save rewrites the FORCED tickets from the live set but carries
    /// every other stored ticket (a portal ticket here, with a field this
    /// build does not model) over verbatim: not reconstructed, not lost.
    #[test]
    fn saving_tickets_preserves_non_forced_entries_verbatim() {
        let dir = std::env::temp_dir().join(format!("beichen-tickets-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(CHUNK_TICKETS_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut portal = Compound::new();
        portal.insert("chunk_pos", Tag::IntArray(vec![1, 2]));
        portal.insert("type", Tag::String("minecraft:portal".to_string()));
        portal.put_int("level", 15);
        portal.put_int("ticks_left", 5);
        portal.put_str("dp_future_field", "keep");
        let mut stale_forced = Compound::new();
        stale_forced.insert("chunk_pos", Tag::IntArray(vec![9, 9]));
        stale_forced.insert("type", Tag::String(TICKET_FORCED.to_string()));
        stale_forced.put_int("level", FORCED_TICKET_LEVEL);
        let mut data = Compound::new();
        data.insert(
            "tickets",
            Tag::List(mc_nbt::List(vec![
                Tag::Compound(portal.clone()),
                Tag::Compound(stale_forced),
                Tag::String("malformed".into()),
            ])),
        );
        let mut root = Compound::new();
        root.insert("data", Tag::Compound(data));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        std::fs::write(&path, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();

        // Only the portal ticket reconstructs to nothing; the forced set
        // is the stale entry's position until the save replaces it.
        assert_eq!(read_chunk_tickets(&dir), FxHashSet::from_iter([ChunkPos::new(9, 9)]));

        let mut forced = FxHashSet::default();
        forced.insert(ChunkPos::new(3, -7));
        save_chunk_tickets(&dir, &forced);
        crate::fswriter::drain();
        let bytes = std::fs::read(&path).expect("file");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).expect("nbt");
        let Some(Tag::List(list)) = root.get_compound("data").and_then(|d| d.get("tickets")) else {
            panic!("tickets list");
        };
        assert_eq!(list.0.len(), 2, "portal preserved verbatim plus the live forced ticket");
        assert_eq!(list.0[0], Tag::Compound(portal), "the portal entry is byte-for-byte the stored one");
        let Tag::Compound(entry) = &list.0[1] else { panic!("forced entry") };
        assert_eq!(entry.get_int_array("chunk_pos"), Some(&[3, -7][..]));
        assert_eq!(read_chunk_tickets(&dir), forced);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A datapack-registered clock and an unknown field inside a modeled
    /// clock survive a `world_clocks.dat` save; the modeled clocks take
    /// the live values.
    #[test]
    fn saving_clocks_preserves_unmodeled_clocks_and_fields() {
        let dir = std::env::temp_dir().join(format!("beichen-clocks-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(WORLD_CLOCKS_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut overworld = Compound::new();
        overworld.insert("total_ticks", Tag::Long(111));
        overworld.put_str("dp_future_field", "keep");
        let mut custom = Compound::new();
        custom.insert("total_ticks", Tag::Long(123));
        custom.put_float("rate", 0.5);
        let mut map = Compound::new();
        map.insert(OVERWORLD_CLOCK, Tag::Compound(overworld));
        map.insert("datapack:custom_clock", Tag::Compound(custom));
        let mut root = Compound::new();
        root.insert("data", Tag::Compound(map));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        std::fs::write(&path, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();

        save_world_clocks(&dir, WorldClocks::at(6000, 42));
        crate::fswriter::drain();
        let bytes = std::fs::read(&path).expect("file");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).expect("nbt");
        let map = root.get_compound("data").expect("clock map");
        let ow = map.get_compound(OVERWORLD_CLOCK).expect("overworld clock");
        assert_eq!(ow.get_long("total_ticks"), Some(6000), "the modeled clock takes the live value");
        assert_eq!(ow.get_str("dp_future_field"), Some("keep"), "its unknown field survives");
        let custom = map.get_compound("datapack:custom_clock").expect("custom clock preserved");
        assert_eq!(custom.get_long("total_ticks"), Some(123));
        assert_eq!(custom.get_float("rate"), Some(0.5));
        assert_eq!(map.get_compound(THE_END_CLOCK).and_then(|c| c.get_long("total_ticks")), Some(42));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ReenableSpectatorsGenerateChunksInHardcoreWorldsFileFix`: a singleplayer,
    /// hardcore world below 4899 gets the rule back to true, and the file's own `DataVersion`
    /// survives the rewrite.
    #[test]
    fn hardcore_singleplayer_world_gets_spectators_generate_chunks() {
        let dir = std::env::temp_dir().join(format!("beichen-spectators-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(crate::gamerules::SAVED_FILE).parent().unwrap()).unwrap();
        let mut root = Compound::new();
        let mut rules = Compound::new();
        rules.put_byte(SPECTATORS_GENERATE_CHUNKS, 0);
        rules.put_byte("minecraft:do_daylight_cycle", 0);
        root.insert("data", Tag::Compound(rules));
        root.put_int("DataVersion", 4800);
        let bytes = mc_nbt::write_gzip_named("", &root).unwrap();
        std::fs::write(dir.join(crate::gamerules::SAVED_FILE), bytes).unwrap();

        let mut ld = level_dat(4800);
        ld.insert("singleplayer_uuid", Tag::IntArray(vec![1, 2, 3, 4]));
        let mut settings = Compound::new();
        settings.put_bool("hardcore", true);
        ld.insert("difficulty_settings", Tag::Compound(settings));
        reenable_spectators_generate_chunks(&dir, &ld, 4800);

        let bytes = std::fs::read(dir.join(crate::gamerules::SAVED_FILE)).unwrap();
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
        let rules = root.get_compound("data").unwrap();
        assert_eq!(rules.get_byte(SPECTATORS_GENERATE_CHUNKS), Some(1), "the rule is re-enabled");
        assert_eq!(rules.get_byte("minecraft:do_daylight_cycle"), Some(0), "other rules are kept");
        assert_eq!(root.get_int("DataVersion"), Some(4800), "the file's own version is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// : the fix needs BOTH `singleplayer_uuid` and `difficulty_settings.hardcore`, and a
    /// world at or above 4899 is left as stored (`FileFixerUpper.requiresFileFixing`).
    #[test]
    fn the_spectator_fix_needs_singleplayer_hardcore_and_an_old_world() {
        let dir = std::env::temp_dir().join(format!("beichen-spectators-no-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(crate::gamerules::SAVED_FILE).parent().unwrap()).unwrap();
        let mut root = Compound::new();
        let mut rules = Compound::new();
        rules.put_byte(SPECTATORS_GENERATE_CHUNKS, 0);
        root.insert("data", Tag::Compound(rules));
        root.put_int("DataVersion", 4800);
        let bytes = mc_nbt::write_gzip_named("", &root).unwrap();
        std::fs::write(dir.join(crate::gamerules::SAVED_FILE), bytes).unwrap();

        let rule = || {
            let bytes = std::fs::read(dir.join(crate::gamerules::SAVED_FILE)).unwrap();
            let (_n, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
            root.get_compound("data").unwrap().get_byte(SPECTATORS_GENERATE_CHUNKS)
        };

        // No `singleplayer_uuid` (never loaded in singleplayer).
        let mut not_singleplayer = level_dat(4800);
        let mut settings = Compound::new();
        settings.put_bool("hardcore", true);
        not_singleplayer.insert("difficulty_settings", Tag::Compound(settings));
        reenable_spectators_generate_chunks(&dir, &not_singleplayer, 4800);
        assert_eq!(rule(), Some(0), "no singleplayer_uuid: unchanged");

        // `singleplayer_uuid`, but not hardcore.
        let mut not_hardcore = level_dat(4800);
        not_hardcore.insert("singleplayer_uuid", Tag::IntArray(vec![1, 2, 3, 4]));
        let mut settings = Compound::new();
        settings.put_bool("hardcore", false);
        not_hardcore.insert("difficulty_settings", Tag::Compound(settings));
        reenable_spectators_generate_chunks(&dir, &not_hardcore, 4800);
        assert_eq!(rule(), Some(0), "not hardcore: unchanged");

        // Both, but a current world: vanilla has already run the fix.
        let mut current = level_dat(mc_data::DATA_VERSION);
        current.insert("singleplayer_uuid", Tag::IntArray(vec![1, 2, 3, 4]));
        let mut settings = Compound::new();
        settings.put_bool("hardcore", true);
        current.insert("difficulty_settings", Tag::Compound(settings));
        reenable_spectators_generate_chunks(&dir, &current, mc_data::DATA_VERSION);
        assert_eq!(rule(), Some(0), "a current world is read as stored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// : a missing `game_rules.dat` is not created (`read().ifPresent`).
    #[test]
    fn no_game_rules_file_is_created() {
        let dir = std::env::temp_dir().join(format!("beichen-spectators-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ld = level_dat(4800);
        ld.insert("singleplayer_uuid", Tag::IntArray(vec![1, 2, 3, 4]));
        let mut settings = Compound::new();
        settings.put_bool("hardcore", true);
        ld.insert("difficulty_settings", Tag::Compound(settings));
        reenable_spectators_generate_chunks(&dir, &ld, 4800);
        assert!(!dir.join(crate::gamerules::SAVED_FILE).exists(), "no file is created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `LevelDatToSavedDataPreparationFix.fixWeatherData`: a pre-4771 `level.dat`'s five
    /// weather fields are seeded into `weather.dat`, which is the file the port reads.
    #[test]
    fn a_pre_4771_level_dat_seeds_the_weather_file() {
        let dir = std::env::temp_dir().join(format!("beichen-weather-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ld = level_dat(4671);
        ld.put_int("clearWeatherTime", 111);
        ld.put_int("rainTime", 222);
        ld.put_int("thunderTime", 333);
        ld.put_bool("raining", true);
        seed_weather_from_level_dat(&dir, &ld, 4671);

        let path = crate::weather::saved_data_path(&dir);
        let bytes = std::fs::read(&path).expect("weather.dat is seeded");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
        let data = root.get_compound("data").unwrap();
        assert_eq!(data.get_int("clear_weather_time"), Some(111));
        assert_eq!(data.get_int("rain_time"), Some(222));
        assert_eq!(data.get_int("thunder_time"), Some(333));
        assert_eq!(data.get_byte("raining"), Some(1));
        assert_eq!(data.get_byte("thundering"), Some(0));
        // The file the loader reads answers the same state.
        assert_eq!(crate::weather::load(&dir).rain_time, 222);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An existing `weather.dat` is never overwritten: the preparation fix's key removals are not
    /// applied, so re-running on every boot would otherwise reset the live weather.
    #[test]
    fn an_existing_weather_file_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("beichen-weather-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let weather = crate::state::WeatherData {
            clear_weather_time: 1,
            rain_time: 2,
            thunder_time: 3,
            raining: false,
            thundering: false,
        };
        crate::weather::save(&dir, &weather).unwrap();
        crate::fswriter::drain();

        let mut ld = level_dat(4671);
        ld.put_int("rainTime", 999);
        seed_weather_from_level_dat(&dir, &ld, 4671);
        assert_eq!(crate::weather::load(&dir), weather, "the existing file wins");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A current `level.dat` keeps its weather where it is: the fixer is keyed 4771.
    #[test]
    fn a_current_level_dat_does_not_seed_weather() {
        let dir = std::env::temp_dir().join(format!("beichen-weather-current-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ld = level_dat(mc_data::DATA_VERSION);
        ld.put_int("rainTime", 999);
        seed_weather_from_level_dat(&dir, &ld, mc_data::DATA_VERSION);
        assert!(!crate::weather::saved_data_path(&dir).exists(), "no file is seeded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rules_file(dir: &Path) -> Compound {
        let bytes = std::fs::read(dir.join(crate::gamerules::SAVED_FILE)).expect("game_rules.dat is seeded");
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
        root.get_compound("data").unwrap().clone()
    }

    /// `GameRuleRegistryFix` + `LevelDatToSavedDataFileFix`: a pre-4658 `level.dat` `GameRules` map is converted and
    /// extracted into `game_rules.dat`; `doFireTick=false` becomes fire radius 0.
    #[test]
    fn a_legacy_game_rules_map_seeds_game_rules_dat() {
        let dir = std::env::temp_dir().join(format!("beichen-rules-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut legacy = Compound::new();
        legacy.put_str("doFireTick", "false");
        legacy.put_str("keepInventory", "true");
        let mut ld = level_dat(4400);
        ld.insert("GameRules", Tag::Compound(legacy));
        seed_game_rules_from_level_dat(&dir, &ld, 4400);
        let rules = rules_file(&dir);
        assert_eq!(rules.get_int("minecraft:fire_spread_radius_around_player"), Some(0));
        assert_eq!(rules.get_byte("minecraft:keep_inventory"), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 4658..4771 `level.dat` already carries registry ids in `game_rules`; the extraction copies it as is.
    #[test]
    fn a_registry_game_rules_compound_is_extracted_unchanged() {
        let dir = std::env::temp_dir().join(format!("beichen-rules-registry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut rules = Compound::new();
        rules.put_byte("minecraft:pvp", 0);
        rules.put_int("minecraft:random_tick_speed", 11);
        let mut ld = level_dat(4671);
        ld.insert("game_rules", Tag::Compound(rules));
        seed_game_rules_from_level_dat(&dir, &ld, 4671);
        let seeded = rules_file(&dir);
        assert_eq!(seeded.get_byte("minecraft:pvp"), Some(0));
        assert_eq!(seeded.get_int("minecraft:random_tick_speed"), Some(11));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An existing `game_rules.dat` wins (the level.dat keys stay, so a re-run would clobber live rules), and a
    /// world at or above 4772 is read as stored.
    #[test]
    fn an_existing_or_current_game_rules_file_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("beichen-rules-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut legacy = Compound::new();
        legacy.put_str("keepInventory", "true");
        let mut ld = level_dat(4400);
        ld.insert("GameRules", Tag::Compound(legacy));
        seed_game_rules_from_level_dat(&dir, &ld, mc_data::DATA_VERSION);
        assert!(!dir.join(crate::gamerules::SAVED_FILE).exists(), "a current world seeds nothing");

        let mut values = crate::gamerules::defaults();
        values.insert("keep_inventory".into(), 0);
        std::fs::create_dir_all(dir.join("data/minecraft")).unwrap();
        crate::gamerules::save_file(&dir, &values);
        crate::fswriter::drain();
        seed_game_rules_from_level_dat(&dir, &ld, 4400);
        assert_eq!(rules_file(&dir).get_byte("minecraft:keep_inventory"), Some(0), "the existing file wins");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
