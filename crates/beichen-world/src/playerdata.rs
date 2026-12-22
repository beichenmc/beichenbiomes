//! Player-data persistence — the `EnderItems` and `Inventory` slices of
//! vanilla's `<world>/players/data/<uuid>.dat` (gzip NBT, `PlayerDataStorage`,
//! `LevelResource.PLAYER_DATA_DIR` = `players/data`).
//!
//! This server keeps only the pieces of player data that have durable
//! meaning today: the ender-chest container (`PlayerEnderChestContainer`)
//! and the survival inventory (`Inventory` items + armour + offhand —
//! required by W3.8's offline InvSee round-trip). The file shape is the
//! vanilla one — a gzip NBT compound with an `EnderItems` list of
//! `{Slot, id, count, components?}` entries (the same
//! `ContainerHelper.saveAllItems` shape block entities use) plus the
//! `Inventory` list of `Inventory.save` — so a vanilla reader can consume
//! it. Unknown root fields (position, health, …) are preserved verbatim on
//! write (`Player.readAdditionalSaveData` parity: we never clobber what we
//! do not model).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use mc_nbt::{Compound, Tag};
use mc_protocol::item::{ItemStack, Slot};
use uuid::Uuid;

use crate::items_nbt::{items_to_be, stack_from_be};

/// Player-data writes queued on the fs-writer and not yet on disk. The autosave holds its chunk writes while this is non-zero, so
/// a cycle's players are stored before its chunks (`World::autosave_hold`).
static WRITES_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// One queued player write, counted until the job carrying it is dropped: the drop also covers a panicking or never-run job.
struct InFlight;

impl InFlight {
    fn new() -> Self {
        WRITES_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
        InFlight
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        WRITES_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// How many player-data writes are queued on the fs-writer and not yet on disk.
pub fn writes_in_flight() -> usize {
    WRITES_IN_FLIGHT.load(Ordering::Acquire)
}

/// `PlayerEnderChestContainer.SLOTS` = 27.
pub const ENDER_SLOTS: usize = 27;

/// `Inventory` container slots 0..=40 (`Inventory.getItem` numbering:
/// `items` 0..35 — hotbar 0..8 then main 9..35, `armor` 36..39 feet→head,
/// `offhand` 40). `Inventory` (`save`/`load` slot keys).
pub const INV_SLOTS: usize = 41;

/// One player's persisted data.
#[derive(Clone, Debug, Default)]
pub struct PlayerData {
    /// `EnderItems` — indexed by container slot 0..26.
    pub ender_items: Vec<Slot>,
    /// `Inventory` — indexed by container slot 0..40 (`INV_SLOTS`).
    pub inventory: Vec<Slot>,
    /// The file's root compound as read (empty for a fresh player): writes
    /// update `EnderItems`/`Inventory` in place so the fields this server
    /// does not model survive a read-modify-write.
    pub root: Compound,
}

impl PlayerData {
    /// Vanilla `PlayerEnderChestContainer` starts empty.
    pub fn empty() -> Self {
        Self {
            ender_items: vec![Slot(None); ENDER_SLOTS],
            inventory: vec![Slot(None); INV_SLOTS],
            root: Compound::new(),
        }
    }
}

pub(crate) fn path_for(world_dir: &Path, uuid: &Uuid) -> PathBuf {
    world_dir.join("players/data").join(format!("{uuid}.dat"))
}

/// `<world>/players/advancements/<uuid>.json` — the player's advancement progress
/// (`PlayerAdvancements.save`; `LevelResource.PLAYER_ADVANCEMENTS_DIR` = `players/advancements`).
pub fn advancements_path(world_dir: &Path, uuid: &Uuid) -> PathBuf {
    world_dir.join("players/advancements").join(format!("{uuid}.json"))
}

/// `PlayerStorageFileFix`'s directory moves (`PlayerStorageFileFix`): the world-root
/// `playerdata/`, `advancements/` and `stats/` directories become `players/data/`,
/// `players/advancements/` and `players/stats/` (`LevelResource`).
const LEGACY_DIR_MOVES: [(&str, &str); 3] = [
    ("playerdata", "players/data"),
    ("advancements", "players/advancements"),
    ("stats", "players/stats"),
];

/// `PlayerStorageFileFix` (4772, `DataFixers`): move a legacy world-root player-data
/// directory under `players/` once, at world open.
///
/// Vanilla moves the whole directory (`FileFixOperations.move` → `FileFixUtil.moveFile`,
/// `FileFixUtil`, which refuses an existing target) and only below `DataVersion` 4772
/// (`FileFixerUpper.requiresFileFixing`, `FileFixerUpper`). This server moves file by
/// file and runs whenever the legacy directory exists, because it wrote `playerdata/` under current
/// `DataVersion`s before the path moved. Idempotent: a file already at the new path is never
/// overwritten, and an emptied legacy directory is removed.
pub fn migrate_legacy_dirs(world_dir: &Path) {
    for (from, to) in LEGACY_DIR_MOVES {
        migrate_legacy_dir(world_dir, from, to);
    }
}

fn migrate_legacy_dir(world_dir: &Path, from: &str, to: &str) {
    let src = world_dir.join(from);
    let Ok(entries) = std::fs::read_dir(&src) else {
        return;
    };
    let dst = world_dir.join(to);
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        if !file_type.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let target = dst.join(name);
        if target.exists() {
            tracing::debug!(
                "player-data migration: {} already exists, keeping it over {}",
                target.display(),
                entry.path().display()
            );
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(&dst) {
            tracing::warn!("player-data migration: cannot create {}: {e}", dst.display());
            return;
        }
        match std::fs::rename(entry.path(), &target) {
            Ok(()) => tracing::info!(
                "player-data migration: moved {} to {}",
                entry.path().display(),
                target.display()
            ),
            Err(e) => tracing::warn!(
                "player-data migration: cannot move {} to {}: {e}",
                entry.path().display(),
                target.display()
            ),
        }
    }
    // Drop the legacy directory once nothing is left in it; a file that was kept because the
    // target existed stays behind, so the directory is left alone.
    if std::fs::read_dir(&src).is_ok_and(|mut left| left.next().is_none()) {
        let _ = std::fs::remove_dir(&src);
    }
}

/// Whether `<world>/players/data/<uuid>.dat` exists: a file this process queued counts, before its write lands. Vanilla
/// `OfflinePlayer.hasPlayedBefore()` reads the same file.
pub fn exists(world_dir: &Path, uuid: &Uuid) -> bool {
    let path = path_for(world_dir, uuid);
    WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&path)
        || path.is_file()
}

/// `<uuid>.dat_old`: the copy the previous save kept (`PlayerDataStorage.save` → `Util.safeReplaceFile`).
fn old_path_for(world_dir: &Path, uuid: &Uuid) -> PathBuf {
    world_dir.join("players/data").join(format!("{uuid}.dat_old"))
}

/// In-memory live player state captured on the tick thread when a disconnect
/// save misses the playerdata read cache and is offloaded to the fs-writer.
#[derive(Clone, Debug)]
pub struct QuitOverlay {
    pub ender_items: Vec<Slot>,
    pub inventory: Vec<Slot>,
    pub view: Compound,
    pub clear_keys: &'static [&'static str],
}

fn apply_overlay(data: &mut PlayerData, overlay: &QuitOverlay) {
    data.ender_items = overlay.ender_items.clone();
    data.inventory = overlay.inventory.clone();
    for key in overlay.clear_keys {
        data.root.remove(key);
    }
    for (key, tag) in overlay.view.iter() {
        data.root.insert(key, tag.clone());
    }
}

fn load_player_data_base(world_dir: &Path, uuid: &Uuid) -> std::io::Result<PlayerData> {
    let path = path_for(world_dir, uuid);
    if let Some(queued) = WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_cloned(&path)
    {
        return Ok(queued);
    }
    let root = match read_root(&path, true)? {
        Some(root) => root,
        None => match read_root(&old_path_for(world_dir, uuid), false)? {
            Some(root) => root,
            None => return Ok(PlayerData::empty()),
        },
    };
    Ok(finish_load(root, &path))
}

/// `PlayerDataStorage.load` — read `EnderItems` + `Inventory`. A missing file is a new player; a `.dat` that does not decode is
/// copied aside to `<uuid>_corrupted_<stamp>.dat` (vanilla `backup`, `PlayerDataStorage`) and the load falls back to
/// `<uuid>.dat_old` (`PlayerDataStorage`). A file that EXISTS but cannot be read (EIO, EMFILE, ...) is an `Err`:
/// vanilla would start that player fresh, and the logout save would then replace the only copy with an empty player, so the
/// caller refuses the join and leaves the file alone.
pub fn load_player_data(world_dir: &Path, uuid: &Uuid) -> std::io::Result<PlayerData> {
    let path = path_for(world_dir, uuid);
    let mut data = load_player_data_base(world_dir, uuid)?;
    let pending = WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_quit
        .get(&path)
        .map(|(_, overlay)| overlay.clone());
    if let Some(overlay) = pending {
        apply_overlay(&mut data, &overlay);
    }
    Ok(data)
}

/// [`load_player_data`] for a reader that never writes the file back: a file that cannot be read answers an empty
/// container (logged), as a missing one does.
pub fn read_player_data(world_dir: &Path, uuid: &Uuid) -> PlayerData {
    load_player_data(world_dir, uuid).unwrap_or_else(|e| {
        tracing::warn!("playerdata {uuid}: cannot read, answering an empty player: {e}");
        PlayerData::empty()
    })
}

/// What [`cached_player_data`] can answer without a synchronous disk read on
/// the caller's thread.
#[derive(Clone, Debug)]
pub enum CachedPlayerData {
    /// The in-process cache holds the player's file (in-flight write first,
    /// then the bounded recent-read LRU): its root — unknown fields included —
    /// is the merge base. Written data lands here via
    /// [`write_player_data`]'s in-flight insert, so a save updates the cache
    /// before its bytes reach disk.
    Ready(PlayerData),
    /// Not cached yet: an async prime read is queued on the fs-writer (or
    /// already in flight). The caller must defer (never merge over an empty
    /// base) and retry on a later tick; the prime preserves the file's NBT
    /// exactly like a join-time load.
    Priming,
    /// A queued prime already found the file present but unreadable. The
    /// caller settles the player as skipped, exactly like a failed
    /// synchronous [`load_player_data`], instead of deferring forever.
    Unreadable,
}

/// Cache-only [`load_player_data`] for tick-thread saves (checkpoint and
/// autosave drains): never reads or gunzips a file on the calling thread. A
/// cache miss queues one deduped async prime on the fs-writer and answers
/// [`CachedPlayerData::Priming`]; the next drain visit answers `Ready` (or
/// `Unreadable` when the prime read failed). Full/explicit saves keep using
/// [`load_player_data`] with its synchronous disk fallback.
pub fn cached_player_data(world_dir: &Path, uuid: &Uuid) -> CachedPlayerData {
    let path = path_for(world_dir, uuid);
    let queue_prime = {
        let mut cache = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut data) = cache.get_cloned(&path) {
            if let Some((_, overlay)) = cache.pending_quit.get(&path) {
                apply_overlay(&mut data, overlay);
            }
            return CachedPlayerData::Ready(data);
        }
        if cache.prime_failed.remove(&path) {
            return CachedPlayerData::Unreadable;
        }
        cache.prime_pending.len() < MAX_READ_CACHE && cache.prime_pending.insert(path.clone())
    };
    if queue_prime {
        let dir = world_dir.to_path_buf();
        let uuid = *uuid;
        let prime_path = path.clone();
        crate::fswriter::submit(move || {
            // Same load a join performs (corrupt-file quarantine and the
            // `.dat_old` fallback included); existing files prime
            // `recent_reads` inside it, a missing file answers empty and is
            // cached here so the next visit hits.
            let result = load_player_data(&dir, &uuid);
            let mut cache = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            cache.prime_pending.remove(&prime_path);
            match result {
                Ok(data) => {
                    cache.prime_failed.remove(&prime_path);
                    if !cache.contains(&prime_path) {
                        cache.cache_read(prime_path, data);
                    }
                }
                Err(_) => cache.mark_prime_failed(prime_path),
            }
        });
    }
    CachedPlayerData::Priming
}

/// One player file as its root compound. `Ok(None)` when the file is absent or does not decode (a `.dat` that does not decode is
/// first copied aside when `quarantine`); `Err` when it exists but cannot be read.
fn read_root(path: &Path, quarantine: bool) -> std::io::Result<Option<Compound>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match mc_nbt::read_gzip_named(&bytes) {
        Ok((_name, root)) => Ok(Some(root)),
        Err(e) => {
            tracing::warn!("playerdata {}: does not decode ({e})", path.display());
            if quarantine {
                quarantine_copy(path);
            }
            Ok(None)
        }
    }
}

/// `PlayerDataStorage.backup` (`PlayerDataStorage`): `<uuid>.dat` → `<uuid>_corrupted_<stamp>.dat`, beside it.
pub(crate) fn quarantine_copy(path: &Path) {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return };
    let copy = path.with_file_name(format!("{stem}_corrupted_{}.dat", file_name_stamp()));
    match std::fs::copy(path, &copy) {
        Ok(_) => tracing::warn!("corrupt file {} kept aside at {}", path.display(), copy.display()),
        Err(e) => tracing::warn!("cannot copy corrupt file {} aside: {e}", path.display()),
    }
}

/// `FileNameDateFormatter.FORMATTER` (`yyyy-MM-dd_HH-mm-ss`), in UTC: the server's host clock is UTC, and the name only needs to
/// sort and stay unique per second.
fn file_name_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400) + 719_468;
    let sod = secs.rem_euclid(86_400);
    // Days since 0000-03-01 to a civil date (Howard Hinnant's `civil_from_days`).
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}_{:02}-{:02}-{:02}",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

/// The decoded root compound as a `PlayerData`: the fixers run at the file's `DataVersion`, then `EnderItems` and `Inventory`
/// are read, and the root is kept for the write-back. Primes the last-known cache: every later read answers from it, so the
/// autosave merge never does this disk read + decode on the tick thread again.
fn finish_load(mut root: Compound, path: &Path) -> PlayerData {
    // The player fixers run at the file's DataVersion, before the stacks are read. A file without one is
    // read as stored, as the chunk loader does without a DataVersion.
    if let Some(from) = root.get_int("DataVersion") {
        mc_world::datafix::fix_player_data(&mut root, from);
    }
    let mut data = PlayerData::empty();
    if let Some(list) = root.get_list("EnderItems") {
        for tag in list.iter() {
            let Some((slot, stack)) = stack_from_be(tag) else { continue };
            if slot < ENDER_SLOTS {
                data.ender_items[slot] = Slot(Some(stack));
            }
        }
    }
    // `Inventory.load` — `Slot` keys 0..=40 (`INV_SLOTS`).
    if let Some(list) = root.get_list("Inventory") {
        for tag in list.iter() {
            let Some((slot, stack)) = stack_from_be(tag) else { continue };
            if slot < INV_SLOTS {
                data.inventory[slot] = Slot(Some(stack));
            }
        }
    }
    data.root = root;
    WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cache_read(path.to_path_buf(), data.clone());
    data
}

/// Decode a live handoff `PlayerData` root compound directly from RAM (no disk
/// read) and prime the in-process `WRITTEN` cache so subsequent autosaves merge
/// without touching disk.
pub fn decode_player_data_root(world_dir: &Path, uuid: &Uuid, root: Compound) -> PlayerData {
    finish_load(root, &path_for(world_dir, uuid))
}

/// `Player.addAdditionalSaveData`'s `EnderItems` and `Inventory` lists (`Player`). The playerdata file and the
/// `data get entity` view both carry them through this one writer.
pub fn put_items(root: &mut Compound, ender_items: &[Slot], inventory: &[Slot]) {
    root.insert("EnderItems", Tag::List(ender_items_to_be(ender_items)));
    root.insert("Inventory", Tag::List(container_items_to_be(inventory)));
}

/// Maximum number of recently read (clean, on-disk) playerdata entries retained
/// in [`WRITTEN`]'s bounded LRU cache. In-flight writes (and failed writes per L4)
/// are held in `in_flight` until their `fswriter` write succeeds and are evicted
/// immediately once landed (`entry.seq == seq`), keeping idle memory strictly bounded.
const MAX_READ_CACHE: usize = 64;

#[derive(Default)]
struct PlayerDataCache {
    /// Queued / in-flight (or failed-write per L4) entries: `path -> (seq, data)`.
    /// Evicted on `fswriter` completion when `entry.seq == seq`.
    in_flight: rustc_hash::FxHashMap<PathBuf, (u64, PlayerData)>,
    /// Small bounded LRU of recently loaded clean files so join→logout merges
    /// avoid re-reading disk without growing unbounded over server uptime.
    recent_reads: rustc_hash::FxHashMap<PathBuf, (u64, PlayerData)>,
    lru_clock: u64,
    /// Player files an async cache prime (see [`cached_player_data`]) is
    /// currently reading on the fs-writer. One entry per path at most, so
    /// repeated checkpoint visits never queue duplicate reads.
    prime_pending: rustc_hash::FxHashSet<PathBuf>,
    /// Paths whose async prime failed to read the file (exists but
    /// unreadable). Remembered so a checkpoint/autosave drain settles the
    /// player as skipped — exactly like a failed synchronous load — instead
    /// of re-priming (and deferring) forever. Bounded like the read LRU: when
    /// full, an arbitrary entry is forgotten and that player simply re-primes
    /// on a later visit.
    prime_failed: rustc_hash::FxHashSet<PathBuf>,
    /// Deferred quit overlays waiting for the fs-writer to load-merge-write
    /// after a cache miss in `remove_player`. Consulted by `load_player_data`
    /// and `cached_player_data` so a quick rejoin before the writer runs still
    /// sees the latest quit snapshot.
    pending_quit: rustc_hash::FxHashMap<PathBuf, (u64, QuitOverlay)>,
}

impl PlayerDataCache {
    fn contains(&self, path: &Path) -> bool {
        self.in_flight.contains_key(path) || self.recent_reads.contains_key(path)
    }

    fn get_cloned(&mut self, path: &Path) -> Option<PlayerData> {
        if let Some((_, data)) = self.in_flight.get(path) {
            return Some(data.clone());
        }
        if let Some((touch, data)) = self.recent_reads.get_mut(path) {
            self.lru_clock = self.lru_clock.wrapping_add(1);
            *touch = self.lru_clock;
            return Some(data.clone());
        }
        None
    }

    fn mark_prime_failed(&mut self, path: PathBuf) {
        if self.prime_failed.len() >= MAX_READ_CACHE {
            if let Some(old) = self.prime_failed.iter().next().cloned() {
                self.prime_failed.remove(&old);
            }
        }
        self.prime_failed.insert(path);
    }

    fn cache_read(&mut self, path: PathBuf, data: PlayerData) {
        self.prime_failed.remove(&path);
        if self.in_flight.contains_key(&path) {
            return;
        }
        self.lru_clock = self.lru_clock.wrapping_add(1);
        let touch = self.lru_clock;
        self.recent_reads.insert(path, (touch, data));
        while self.recent_reads.len() > MAX_READ_CACHE {
            if let Some(oldest) = self
                .recent_reads
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                self.recent_reads.remove(&oldest);
            } else {
                break;
            }
        }
    }

    fn insert_in_flight(&mut self, path: PathBuf, seq: u64, data: PlayerData) {
        self.pending_quit.remove(&path);
        self.prime_failed.remove(&path);
        self.recent_reads.remove(&path);
        self.in_flight.insert(path, (seq, data));
    }

    fn cache_landed(&mut self, path: &Path, seq: u64) {
        if self.in_flight.get(path).is_some_and(|(s, _)| *s == seq)
            && let Some((key, (_, data))) = self.in_flight.remove_entry(path)
        {
            self.cache_read(key, data);
        }
    }

    fn complete_write(&mut self, path: &Path, seq: u64) {
        if self.in_flight.get(path).is_some_and(|(s, _)| *s == seq) {
            self.in_flight.remove(path);
        }
    }
}

/// In-flight write-back cache + bounded recent-read LRU for player data files.
/// `read_player_data` checks `in_flight` first so logout merges never read stale
/// disk files before a queued write lands; successful `fswriter` completions evict
/// the entry when `entry.seq == seq` while failed writes stay cached (L4).
static WRITTEN: std::sync::LazyLock<std::sync::Mutex<PlayerDataCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(PlayerDataCache::default()));

/// The save generation of each player: bumped by every write of that player's saved files (playerdata, stats,
/// advancements, via [`note_save`]) after the in-process cache already holds the new value. A login task captures it
/// before it reads the files, and the tick discards that read when the generation has moved: a save (a duplicate-session
/// kick, a logout) happened in between, so the file read may predate it (H1). One counter per player ever seen; a
/// `u64` each, bounded by the player count.
static SAVE_GENERATION: std::sync::LazyLock<std::sync::Mutex<rustc_hash::FxHashMap<Uuid, u64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(rustc_hash::FxHashMap::default()));

/// The player's current save generation (0 before any save this process made).
pub fn save_generation(uuid: &Uuid) -> u64 {
    SAVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner()).get(uuid).copied().unwrap_or(0)
}

/// Record that one of the player's saved files was written. Call it after the in-process cache holds the new value.
pub fn note_save(uuid: &Uuid) {
    *SAVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner()).entry(*uuid).or_insert(0) += 1;
}

/// `PlayerDataStorage.save` — write the compound at the root of a gzip NBT
/// file (vanilla's playerdata layout), creating `players/data/` on demand.
/// Only `EnderItems` and `Inventory` are rewritten; every other root field
/// passes through `data.root` untouched.
pub fn write_player_data(world_dir: &Path, uuid: &Uuid, data: &PlayerData) -> std::io::Result<()> {
    let path = path_for(world_dir, uuid);
    let old = old_path_for(world_dir, uuid);
    let mut root = data.root.clone();
    put_items(&mut root, &data.ender_items, &data.inventory);
    let written = PlayerData {
        ender_items: data.ender_items.clone(),
        inventory: data.inventory.clone(),
        root,
    };
    crate::savetrace::record(|| format!("queued player {uuid}"));
    let in_flight = InFlight::new();
    let seq = crate::fswriter::next_seq();
    WRITTEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert_in_flight(path.clone(), seq, written.clone());
    note_save(uuid);
    crate::checkpoint::player(PendingPlayer {
        path, old, uuid: *uuid, seq, root: written.root, _in_flight: in_flight,
        state: AtomicU8::new(PENDING_OPEN),
    });
    Ok(())
}

/// Offload a disconnect save's load-merge-write to the fs-writer when the
/// player's base file was not in `WRITTEN` (`cached_player_data` returned
/// `Priming`). Registers `overlay` in `pending_quit` and bumps `SAVE_GENERATION`
/// synchronously so a quick rejoin before the writer runs still observes the
/// quit snapshot, and performs `encode` + `land` directly on the fs-writer
/// thread so a single `fswriter::drain()` guarantees durability on shutdown.
pub fn queue_deferred_quit_save(world_dir: &Path, uuid: &Uuid, name: &str, overlay: QuitOverlay) {
    let path = path_for(world_dir, uuid);
    let old = old_path_for(world_dir, uuid);
    let seq = crate::fswriter::next_seq();
    {
        let mut cache = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        cache.pending_quit.insert(path.clone(), (seq, overlay.clone()));
        cache.prime_failed.remove(&path);
    }
    note_save(uuid);
    let dir = world_dir.to_path_buf();
    let uuid = *uuid;
    let name = name.to_owned();
    crate::fswriter::submit(move || {
        match load_player_data_base(&dir, &uuid) {
            Ok(mut data) => {
                apply_overlay(&mut data, &overlay);
                put_items(&mut data.root, &data.ender_items, &data.inventory);
                let written = PlayerData {
                    ender_items: data.ender_items,
                    inventory: data.inventory,
                    root: data.root,
                };
                {
                    let mut cache = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
                    if !cache.pending_quit.get(&path).is_some_and(|(s, _)| *s == seq) {
                        return;
                    }
                    cache.pending_quit.remove(&path);
                    cache.insert_in_flight(path.clone(), seq, written.clone());
                }
                let pending = PendingPlayer {
                    path,
                    old,
                    uuid,
                    seq,
                    root: written.root,
                    _in_flight: InFlight::new(),
                    state: AtomicU8::new(PENDING_OPEN),
                };
                match pending.encode() {
                    Ok(bytes) => {
                        if let Err(e) = pending.land(&bytes) {
                            tracing::warn!("playerdata {uuid}: {e}");
                        }
                    }
                    Err(e) => {
                        tracing::warn!("playerdata {uuid}: {e}");
                        pending.retain_failed();
                    }
                }
            }
            Err(e) => {
                let mut cache = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
                if cache.pending_quit.get(&path).is_some_and(|(s, _)| *s == seq) {
                    cache.pending_quit.remove(&path);
                }
                tracing::error!("playerdata save skipped for {name}: the file cannot be read: {e}");
            }
        }
    });
}

/// Settlement states of a [`PendingPlayer`]. Landing and discarding are the
/// two terminal settlements, each evicting only this write's seq-aware
/// in-flight cache entry, so a newer queued write for the same player is
/// never evicted by an older write settling late. A write whose fs attempt
/// failed (encode error, `replace_file` error) is *retained* instead: its
/// cache entry stays so later reads still answer the new data and the next
/// save supersedes it (L4). Only an aborted pre-publication batch — vetoed
/// or unpublished, i.e. a write that was never attempted — is discarded.
const PENDING_OPEN: u8 = 0;
const PENDING_LANDED: u8 = 1;
const PENDING_DISCARDED: u8 = 2;
const PENDING_FAILED: u8 = 3;

/// Keeps the write-back cache and the autosave hold alive through the
/// publication barrier. Compression always runs on the fs-writer.
///
/// Dropping a never-attempted (OPEN) write discards it — checkpoint vetoes
/// and unpublished batches abandon their staged writes by dropping them —
/// while a failed write (FAILED) is retained per L4 and a landed one is
/// already settled. An explicit [`PendingPlayer::discard`] from a checkpoint
/// abort guard discards any non-landed write, failed included.
pub(crate) struct PendingPlayer {
    pub(crate) uuid: Uuid,
    pub(crate) path: PathBuf,
    old: PathBuf,
    seq: u64,
    root: Compound,
    _in_flight: InFlight,
    state: AtomicU8,
}

impl PendingPlayer {
    pub(crate) fn encode(&self) -> anyhow::Result<Vec<u8>> {
        Ok(mc_nbt::write_gzip_named("", &self.root)?)
    }

    /// Evict this write's in-flight cache entry (seq-aware: a newer write
    /// for the same path replaces the entry and is left alone). Called on
    /// the OPEN → LANDED/DISCARDED transitions only; repeat calls are no-ops.
    fn evict_cache_entry(&self) {
        WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).complete_write(&self.path, self.seq);
    }

    /// Discard the write without landing it: the cache entry is evicted so
    /// later reads answer the on-disk file (or `dat_old`), never this vetoed
    /// snapshot. This is the aborted-pre-publication settlement (checkpoint
    /// veto / unpublished batch); explicit discard wins over FAILED too.
    /// Idempotent, and a no-op once landed.
    pub(crate) fn discard(&self) {
        loop {
            match self.state.load(Ordering::Acquire) {
                PENDING_LANDED | PENDING_DISCARDED => return,
                state => {
                    if self
                        .state
                        .compare_exchange(state, PENDING_DISCARDED, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        self.evict_cache_entry();
                        return;
                    }
                }
            }
        }
    }

    /// Mark an attempted-but-failed write retained (L4): the cache entry
    /// stays, so reads keep answering the new data until a later save
    /// supersedes it. Only an OPEN write transitions; landed/discarded are
    /// terminal.
    fn retain_failed(&self) {
        let _ = self.state.compare_exchange(
            PENDING_OPEN,
            PENDING_FAILED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Land the encoded bytes on disk, then settle. Landing twice is a no-op
    /// `Ok`; landing after a discard is an `Err` and writes nothing — a
    /// vetoed snapshot must not reach the file after its batch was rejected.
    /// An fs failure marks the write FAILED (retained per L4, retriable by a
    /// later `land` unless an abort guard discards it first).
    pub(crate) fn land(&self, bytes: &[u8]) -> std::io::Result<()> {
        match self.state.load(Ordering::Acquire) {
            PENDING_LANDED => return Ok(()),
            PENDING_DISCARDED => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "playerdata write discarded before landing",
                ));
            }
            _ => {}
        }
        if let Err(e) = crate::fswriter::replace_file(&self.path, Some(&self.old), bytes) {
            self.retain_failed();
            return Err(e);
        }
        // OPEN or FAILED -> LANDED (a racing explicit discard wins and has
        // already evicted; the bytes are on disk either way).
        loop {
            match self.state.load(Ordering::Acquire) {
                PENDING_LANDED | PENDING_DISCARDED => break,
                state => {
                    if self
                        .state
                        .compare_exchange(state, PENDING_LANDED, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).cache_landed(&self.path, self.seq);
                        break;
                    }
                }
            }
        }
        crate::savetrace::record(|| format!("written player {}", self.uuid));
        Ok(())
    }

    pub(crate) fn queue(self) {
        crate::fswriter::submit(move || {
            match self.encode() {
                Ok(bytes) => {
                    if let Err(e) = self.land(&bytes) {
                        // `land` already marked the write FAILED (retained).
                        tracing::warn!("playerdata {}: {e}", self.uuid);
                    }
                }
                Err(e) => {
                    tracing::warn!("playerdata {}: {e}", self.uuid);
                    self.retain_failed();
                }
            }
        });
    }
}

impl Drop for PendingPlayer {
    fn drop(&mut self) {
        // Abandoned before any land attempt (vetoed/unpublished batch whose
        // owner dropped its staged writes): discard so the cache never
        // serves bytes that were never even attempted. FAILED writes stay
        // retained per L4; LANDED/DISCARDED are already settled. A checkpoint
        // abort guard that must also evict a FAILED batch write calls
        // `discard()` explicitly — drop deliberately does not.
        if self.state.load(Ordering::Acquire) == PENDING_OPEN {
            self.discard();
        }
    }
}

/// `ContainerHelper.saveAllItems(output, enderItems)` — entries with the
/// vanilla `Slot` key.
fn ender_items_to_be(items: &[Slot]) -> mc_nbt::List {
    let stacks: Vec<ItemStack> = items
        .iter()
        .map(|s| s.0.clone().unwrap_or_else(|| ItemStack {
            item: mc_data::item::Item::AIR,
            count: 0,
            patch: Default::default(),
        }))
        .collect();
    items_to_be(&stacks)
}

/// `Inventory.save(ListTag)` — same `{Slot, id, count, components?}` entries,
/// `Slot` = the container slot number (0..=40).
fn container_items_to_be(items: &[Slot]) -> mc_nbt::List {
    ender_items_to_be(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    #[test]
    fn roundtrip_ender_items() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-{}", std::process::id()));
        let uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let mut data = PlayerData::empty();
        data.ender_items[4] = Slot(Some(ItemStack {
            item: Item::from_name("minecraft:diamond_block").unwrap(),
            count: 3,
            patch: Default::default(),
        }));
        // `Inventory` container slot 0 (hotbar 0) + slot 39 (helmet).
        data.inventory[0] = Slot(Some(ItemStack {
            item: Item::from_name("minecraft:gold_ingot").unwrap(),
            count: 5,
            patch: Default::default(),
        }));
        data.inventory[39] = Slot(Some(ItemStack {
            item: Item::from_name("minecraft:diamond_helmet").unwrap(),
            count: 1,
            patch: Default::default(),
        }));
        // A foreign root field must survive the read-modify-write.
        data.root.insert("Health", mc_nbt::Tag::Float(17.5));
        write_player_data(&dir, &uuid, &data).unwrap();
        let back = read_player_data(&dir, &uuid);
        let s = back.ender_items[4].0.clone().unwrap();
        assert_eq!(s.item.name(), "minecraft:diamond_block");
        assert_eq!(s.count, 3);
        assert!(back.ender_items[0].0.is_none());
        let g = back.inventory[0].0.clone().unwrap();
        assert_eq!(g.item.name(), "minecraft:gold_ingot");
        assert_eq!(g.count, 5);
        assert_eq!(back.inventory[39].0.as_ref().unwrap().item.name(), "minecraft:diamond_helmet");
        assert!(back.inventory[1].0.is_none());
        assert_eq!(back.root.get_float("Health"), Some(17.5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write `root` straight to `path`: a raw file the in-process cache never saw.
    fn write_raw(path: &Path, root: &Compound) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, mc_nbt::write_gzip_named("", root).unwrap()).unwrap();
    }

    /// A `.dat` that does not decode is copied aside as `<uuid>_corrupted_<stamp>.dat`, and the load answers from `.dat_old`
    /// (`PlayerDataStorage.load`, `PlayerDataStorage`). Before the fix the corrupt file loaded as an empty player,
    /// and the next logout save replaced the only copy.
    #[test]
    fn a_corrupt_player_file_is_quarantined_and_the_old_copy_answers() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x3333_3333_3333_3333_3333_3333_3333_3333);
        let data_dir = dir.join("players/data");
        let mut old = Compound::new();
        old.insert("Health", mc_nbt::Tag::Float(9.0));
        write_raw(&data_dir.join(format!("{uuid}.dat_old")), &old);
        std::fs::write(data_dir.join(format!("{uuid}.dat")), b"not gzip at all").unwrap();

        let loaded = read_player_data(&dir, &uuid);
        assert_eq!(loaded.root.get_float("Health"), Some(9.0), "the .dat_old copy answers");
        let corrupted: Vec<String> = std::fs::read_dir(&data_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{uuid}_corrupted_")) && n.ends_with(".dat"))
            .collect();
        assert_eq!(corrupted.len(), 1, "the corrupt file is copied aside: {corrupted:?}");
        assert_eq!(std::fs::read(data_dir.join(&corrupted[0])).unwrap(), b"not gzip at all");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Util.safeReplaceFile` keeps the file a save replaces as `<uuid>.dat_old` (`PlayerDataStorage.save`,
    /// `PlayerDataStorage`). Before the fix the previous copy was overwritten in place.
    #[test]
    fn a_save_keeps_the_previous_file_as_dat_old() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x4444_4444_4444_4444_4444_4444_4444_4444);
        let mut first = PlayerData::empty();
        first.root.insert("Health", mc_nbt::Tag::Float(9.0));
        write_player_data(&dir, &uuid, &first).unwrap();
        crate::fswriter::drain();
        let mut second = PlayerData::empty();
        second.root.insert("Health", mc_nbt::Tag::Float(20.0));
        write_player_data(&dir, &uuid, &second).unwrap();
        crate::fswriter::drain();

        let data_dir = dir.join("players/data");
        let read_raw = |name: String| mc_nbt::read_gzip_named(&std::fs::read(data_dir.join(name)).unwrap()).unwrap().1;
        assert_eq!(read_raw(format!("{uuid}.dat")).get_float("Health"), Some(20.0));
        assert_eq!(read_raw(format!("{uuid}.dat_old")).get_float("Health"), Some(9.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A player file that EXISTS but cannot be read is an error, not a new player: a join is refused rather than an empty
    /// player being saved over the only copy. The unreadable file is a directory here (`read` fails with `EISDIR`).
    #[test]
    fn an_unreadable_player_file_is_an_error_not_a_new_player() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-eio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x5555_5555_5555_5555_5555_5555_5555_5555);
        std::fs::create_dir_all(dir.join("players/data").join(format!("{uuid}.dat"))).unwrap();
        assert!(load_player_data(&dir, &uuid).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A logout save after the join reads no file. The join's load primes the in-process cache with the file's root, so the
    /// save lays the leaver's view over that root even when the file is gone from disk, and the unknown keys survive the
    /// round trip. Without the cache the save read and parsed the leaver's file on the tick thread, once per leaver.
    #[test]
    fn a_save_after_the_join_keeps_unknown_keys_without_reading_the_file() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x6666_6666_6666_6666_6666_6666_6666_6666);
        let path = dir.join("players/data").join(format!("{uuid}.dat"));
        let mut file = Compound::new();
        file.insert("SomeModKey", mc_nbt::Tag::Int(7));
        file.insert("Health", mc_nbt::Tag::Float(9.0));
        write_raw(&path, &file);

        let mut leaver = load_player_data(&dir, &uuid).unwrap();
        assert_eq!(leaver.root.get_int("SomeModKey"), Some(7));
        std::fs::remove_file(&path).unwrap();
        leaver.root.insert("Health", mc_nbt::Tag::Float(20.0));
        write_player_data(&dir, &uuid, &leaver).unwrap();
        crate::fswriter::drain();

        let written = mc_nbt::read_gzip_named(&std::fs::read(&path).unwrap()).unwrap().1;
        assert_eq!(written.get_int("SomeModKey"), Some(7), "the unknown key is written back");
        assert_eq!(written.get_float("Health"), Some(20.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The logout write is queued: after `drain` (save-all flush, shutdown) the file on disk must hold the
    /// same `Health` that the cache answers with.
    #[test]
    fn queued_write_is_on_disk_after_drain() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-disk-{}", std::process::id()));
        let uuid = Uuid::from_u128(0x8877_6655_4433_2211_0099_8877_6655_4433);
        let mut data = PlayerData::empty();
        data.root.insert("Health", mc_nbt::Tag::Float(12.25));
        write_player_data(&dir, &uuid, &data).unwrap();
        crate::fswriter::drain();
        let bytes = std::fs::read(path_for(&dir, &uuid)).unwrap();
        let (_, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
        assert_eq!(root.get("Health"), Some(&mc_nbt::Tag::Float(12.25)));
    }

    /// H1: a login read taken before a save must be detectable as stale. The generation moves with the write, and the
    /// cache answers the newly written data at once, while the file on disk still holds the old data (the write is queued).
    #[test]
    fn a_save_moves_the_generation_and_reads_answer_the_new_data_before_the_file_lands() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x0a0b_0c0d_0e0f_1011_1213_1415_1617_1819);
        let before = save_generation(&uuid);

        let mut first = PlayerData::empty();
        first.root.insert("Health", mc_nbt::Tag::Float(9.0));
        write_player_data(&dir, &uuid, &first).unwrap();
        crate::fswriter::drain();
        let after_first = save_generation(&uuid);
        assert!(after_first > before, "a save moves the generation");

        let mut second = PlayerData::empty();
        second.root.insert("Health", mc_nbt::Tag::Float(20.0));
        write_player_data(&dir, &uuid, &second).unwrap();
        assert!(save_generation(&uuid) > after_first, "every save moves it");
        // The second write is queued, not yet on disk: the cache answers it, the file still holds the first.
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(20.0));
        crate::fswriter::drain();
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(20.0));
        assert!(exists(&dir, &uuid));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `LevelResource.PLAYER_DATA_DIR`/`PLAYER_ADVANCEMENTS_DIR` (`LevelResource`): the
    /// files live under `players/`.
    #[test]
    fn paths_are_vanillas_players_directories() {
        let dir = std::path::Path::new("/tmp/world");
        let uuid = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0007);
        assert_eq!(
            path_for(dir, &uuid),
            dir.join("players/data").join(format!("{uuid}.dat"))
        );
        assert_eq!(
            advancements_path(dir, &uuid),
            dir.join("players/advancements").join(format!("{uuid}.json"))
        );
    }

    /// `PlayerStorageFileFix` (`PlayerStorageFileFix`): all three legacy directories move
    /// under `players/`, and a second run is a no-op.
    #[test]
    fn legacy_player_data_directories_move_under_players_once() {
        let dir = std::env::temp_dir().join(format!("beichen-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0011);
        for (legacy, name) in [
            ("playerdata", format!("{uuid}.dat")),
            ("advancements", format!("{uuid}.json")),
            ("stats", format!("{uuid}.json")),
        ] {
            std::fs::create_dir_all(dir.join(legacy)).unwrap();
            std::fs::write(dir.join(legacy).join(&name), name.as_bytes()).unwrap();
        }

        migrate_legacy_dirs(&dir);
        assert!(path_for(&dir, &uuid).is_file(), "playerdata -> players/data");
        assert!(advancements_path(&dir, &uuid).is_file(), "advancements -> players/advancements");
        assert!(
            dir.join("players/stats").join(format!("{uuid}.json")).is_file(),
            "stats -> players/stats"
        );
        assert!(!dir.join("playerdata").exists(), "the emptied legacy directory is removed");
        assert!(!dir.join("advancements").exists());
        assert!(!dir.join("stats").exists());

        // Idempotent: the files are already at the new paths, so a second run changes nothing.
        migrate_legacy_dirs(&dir);
        assert!(path_for(&dir, &uuid).is_file());
        assert!(advancements_path(&dir, &uuid).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file already at the new path is never overwritten (`FileFixUtil.moveFile` refuses an
    /// existing target, `FileFixUtil`), and the legacy copy is left in place.
    #[test]
    fn a_file_already_at_the_new_path_is_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("beichen-migrate-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0022);
        std::fs::create_dir_all(dir.join("playerdata")).unwrap();
        std::fs::create_dir_all(dir.join("players/data")).unwrap();
        std::fs::write(dir.join("playerdata").join(format!("{uuid}.dat")), b"legacy").unwrap();
        std::fs::write(dir.join("players/data").join(format!("{uuid}.dat")), b"newer").unwrap();

        migrate_legacy_dirs(&dir);
        assert_eq!(
            std::fs::read(dir.join("players/data").join(format!("{uuid}.dat"))).unwrap(),
            b"newer",
            "the existing file wins"
        );
        assert!(
            dir.join("playerdata").join(format!("{uuid}.dat")).is_file(),
            "the legacy copy is left alone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn written_cache_evicts_after_fswriter_lands_and_bounds_read_lru() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdead_beef_0000_1111_2222_3333_4444_5555);
        let path = path_for(&dir, &uuid);

        let mut data = PlayerData::empty();
        data.root.insert("Health", mc_nbt::Tag::Float(14.5));
        write_player_data(&dir, &uuid, &data).unwrap();
        crate::fswriter::drain();

        // Once landed on disk, the in-flight entry must be evicted from WRITTEN.
        {
            let guard = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                !guard.in_flight.contains_key(&path),
                "landed playerdata write must be evicted from in_flight cache"
            );
        }
        // Subsequent read loads cleanly from disk.
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(14.5));

        // Verify bounded recent_reads LRU never exceeds MAX_READ_CACHE.
        {
            let mut guard = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..(MAX_READ_CACHE + 20) {
                let p = dir.join(format!("lru-{i}.dat"));
                guard.cache_read(p, PlayerData::empty());
            }
            assert!(
                guard.recent_reads.len() <= MAX_READ_CACHE,
                "recent_reads must stay bounded at <= {MAX_READ_CACHE}, got {}",
                guard.recent_reads.len()
            );
            guard.recent_reads.retain(|p, _| !p.starts_with(&dir));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Build a `PendingPlayer` exactly as [`write_player_data`] does (root
    /// cloned in, in-flight cache entry at `seq`), without queueing it: the
    /// settlement tests drive `land`/`discard`/drop themselves.
    fn pending_for(dir: &Path, uuid: &Uuid, seq: u64, health: f32) -> PendingPlayer {
        let path = path_for(dir, uuid);
        let mut root = Compound::new();
        root.insert("Health", Tag::Float(health));
        let data = PlayerData { ender_items: vec![], inventory: vec![], root: root.clone() };
        WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).insert_in_flight(path.clone(), seq, data);
        PendingPlayer {
            uuid: *uuid,
            path,
            old: old_path_for(dir, uuid),
            seq,
            root,
            _in_flight: InFlight::new(),
            state: AtomicU8::new(PENDING_OPEN),
        }
    }

    fn in_flight_seq(dir: &Path, uuid: &Uuid) -> Option<u64> {
        WRITTEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .get(&path_for(dir, uuid))
            .map(|(seq, _)| *seq)
    }

    /// A vetoed/discarded write must never be served as landed data, must
    /// never reach the file afterwards, and settling it must be idempotent.
    /// Dropping an unsettled write (the abandoned-batch path) discards it
    /// the same way.
    #[test]
    fn discarded_pending_never_lands_and_drop_discards() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-discard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0001_0000_0000_0000_0000_0000_0001);

        let vetoed = pending_for(&dir, &uuid, 41, 3.0);
        assert_eq!(in_flight_seq(&dir, &uuid), Some(41), "queued write holds a cache entry");
        vetoed.discard();
        vetoed.discard(); // idempotent
        assert_eq!(in_flight_seq(&dir, &uuid), None, "discard evicts the cache entry");
        assert!(
            vetoed.land(&vetoed.encode().unwrap()).is_err(),
            "a vetoed snapshot must not land after its batch was rejected"
        );
        assert!(!path_for(&dir, &uuid).exists(), "nothing reached the file");
        drop(vetoed); // drop after discard: still a no-op

        {
            let dropped = pending_for(&dir, &uuid, 42, 4.0);
            assert_eq!(in_flight_seq(&dir, &uuid), Some(42));
            drop(dropped);
        }
        assert_eq!(in_flight_seq(&dir, &uuid), None, "drop discards an unsettled write");
        assert!(!path_for(&dir, &uuid).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Landing settles exactly once: the bytes reach the file, the cache
    /// entry is evicted, and repeat land/discard/drop calls change nothing.
    #[test]
    fn landed_pending_is_idempotent_and_evicts_cache() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-land-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0002_0000_0000_0000_0000_0000_0002);

        let pending = pending_for(&dir, &uuid, 43, 7.5);
        let bytes = pending.encode().unwrap();
        pending.land(&bytes).unwrap();
        assert_eq!(in_flight_seq(&dir, &uuid), None, "landed write evicts its cache entry");
        pending.land(&bytes).unwrap(); // idempotent
        pending.discard(); // no-op after landing
        pending.land(&bytes).unwrap();
        let (_, root) = mc_nbt::read_gzip_named(&std::fs::read(path_for(&dir, &uuid)).unwrap()).unwrap();
        assert_eq!(root.get_float("Health"), Some(7.5));
        drop(pending);
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(7.5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failed normal write is retained in the writeback cache (L4): reads
    /// keep answering the new data, dropping the failed handle does not
    /// evict it, and only an explicit discard (the aborted-prepub
    /// settlement) evicts it — after which landing is refused.
    #[test]
    fn failed_land_is_retained_until_explicit_discard() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0004_0000_0000_0000_0000_0000_0004);
        // A directory at the target path makes `replace_file` fail.
        std::fs::create_dir_all(path_for(&dir, &uuid)).unwrap();

        let failed = pending_for(&dir, &uuid, 61, 5.0);
        assert!(failed.land(&failed.encode().unwrap()).is_err());
        assert_eq!(in_flight_seq(&dir, &uuid), Some(61), "failed write stays cached (L4)");
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(5.0));
        drop(failed);
        assert_eq!(in_flight_seq(&dir, &uuid), Some(61), "drop must not evict a retained failure");

        let aborted = pending_for(&dir, &uuid, 62, 6.0);
        assert!(aborted.land(&aborted.encode().unwrap()).is_err());
        aborted.discard();
        assert_eq!(in_flight_seq(&dir, &uuid), None, "explicit discard evicts even a failed write");
        assert!(aborted.land(&aborted.encode().unwrap()).is_err(), "discarded write never lands");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settling an older write late (veto lands after a newer save queued)
    /// must not evict the newer write's cache entry — the seq check in
    /// `complete_write` is what keeps the freshest snapshot authoritative.
    #[test]
    fn discard_is_seq_aware_and_keeps_the_newer_write_cached() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-seq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0003_0000_0000_0000_0000_0000_0003);

        let older = pending_for(&dir, &uuid, 51, 1.0);
        let newer = pending_for(&dir, &uuid, 52, 2.0);
        older.discard();
        assert_eq!(in_flight_seq(&dir, &uuid), Some(52), "older discard must not evict the newer entry");
        assert_eq!(read_player_data(&dir, &uuid).root.get_float("Health"), Some(2.0));
        newer.discard();
        assert_eq!(in_flight_seq(&dir, &uuid), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `cached_player_data` never reads on the caller's thread: a miss
    /// answers `Priming`, the fs-writer prime preserves the file's unknown
    /// NBT fields, and the next visit answers `Ready` from cache (even after
    /// the file is removed underneath).
    #[test]
    fn cache_miss_primes_async_and_then_hits_without_disk() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-prime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0004_0000_0000_0000_0000_0000_0004);
        let path = path_for(&dir, &uuid);
        let mut file = Compound::new();
        file.insert("SomeModKey", Tag::Int(9));
        file.insert("Health", Tag::Float(11.0));
        write_raw(&path, &file);

        assert!(
            matches!(cached_player_data(&dir, &uuid), CachedPlayerData::Priming),
            "first visit must defer to the async prime, not read synchronously"
        );
        crate::fswriter::drain();
        std::fs::remove_file(&path).unwrap();
        match cached_player_data(&dir, &uuid) {
            CachedPlayerData::Ready(data) => {
                assert_eq!(data.root.get_int("SomeModKey"), Some(9), "unknown keys survive the prime");
                assert_eq!(data.root.get_float("Health"), Some(11.0));
            }
            other => panic!("expected Ready after prime, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that exists but cannot be read settles as `Unreadable` after
    /// its prime fails, so a drain drops the player (like a failed
    /// synchronous load) instead of deferring it forever.
    #[test]
    fn unreadable_prime_settles_as_unreadable() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-primefail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0005_0000_0000_0000_0000_0000_0005);
        // A directory where the file belongs: reads fail with EISDIR.
        std::fs::create_dir_all(path_for(&dir, &uuid)).unwrap();

        assert!(matches!(cached_player_data(&dir, &uuid), CachedPlayerData::Priming));
        crate::fswriter::drain();
        assert!(
            matches!(cached_player_data(&dir, &uuid), CachedPlayerData::Unreadable),
            "a failed prime settles instead of re-deferring forever"
        );
        // A transient failure must not permanently suppress later saves.
        std::fs::remove_dir(path_for(&dir, &uuid)).unwrap();
        assert!(matches!(cached_player_data(&dir, &uuid), CachedPlayerData::Priming));
        crate::fswriter::drain();
        assert!(matches!(cached_player_data(&dir, &uuid), CachedPlayerData::Ready(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_quit_save_visible_on_immediate_rejoin_and_lands_on_drain() {
        let dir = std::env::temp_dir().join(format!("beichen-playerdata-defquit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0xdd00_0006_0000_0000_0000_0000_0000_0006);
        let path = path_for(&dir, &uuid);

        let mut on_disk = Compound::new();
        on_disk.insert("SomeModKey", Tag::Int(42));
        on_disk.insert("StaleKey", Tag::Int(1));
        on_disk.insert("Health", Tag::Float(5.0));
        write_raw(&path, &on_disk);

        let mut inv = vec![Slot(None); INV_SLOTS];
        inv[0] = Slot(Some(ItemStack {
            item: Item::from_name("minecraft:emerald").unwrap(),
            count: 7,
            patch: Default::default(),
        }));
        let mut view = Compound::new();
        view.insert("Health", Tag::Float(18.5));

        let gen_before = save_generation(&uuid);
        queue_deferred_quit_save(
            &dir,
            &uuid,
            "QuickRejoiner",
            QuitOverlay {
                ender_items: vec![Slot(None); ENDER_SLOTS],
                inventory: inv,
                view,
                clear_keys: &["StaleKey"],
            },
        );
        assert!(save_generation(&uuid) > gen_before, "save_generation must bump immediately");

        // Fast rejoin before fswriter::drain() runs must observe the quit overlay.
        let rejoined = load_player_data(&dir, &uuid).unwrap();
        assert_eq!(rejoined.root.get_int("SomeModKey"), Some(42));
        assert_eq!(rejoined.root.get_int("StaleKey"), None);
        assert_eq!(rejoined.root.get_float("Health"), Some(18.5));
        assert_eq!(
            rejoined.inventory[0].0.as_ref().map(|s| (s.item.name(), s.count)),
            Some(("minecraft:emerald", 7))
        );

        assert!(crate::fswriter::drain());
        let (_, disk_root) = mc_nbt::read_gzip_named(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk_root.get_int("SomeModKey"), Some(42));
        assert_eq!(disk_root.get_int("StaleKey"), None);
        assert_eq!(disk_root.get_float("Health"), Some(18.5));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
