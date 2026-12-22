//! Per-chunk simulation ticket levels — vanilla `DistanceManager`'s answer to
//! "does this chunk tick entities, blocks and random ticks?".
//!
//! Vanilla anchors:
//! - `TicketType` — the ticket kinds. Only the tickets whose flags
//!   include `FLAG_SIMULATION` (4, `TicketType`) reach the simulation
//!   tracker at all (`TicketStorage.getLowestTicket`,
//!   `TicketStorage`):
//!
//!   | type                | flags | ticket level              | source |
//!   |---------------------|-------|---------------------------|--------|
//!   | `PLAYER_SPAWN`      | 2     | 30 (`FULL` − 3)           | loading only — `PrepareSpawnTask` |
//!   | `SPAWN_SEARCH`      | 2     | 33 (`FULL` − 0)           | loading only — `PlayerSpawnFinder` |
//!   | `PLAYER_LOADING`    | 2     | 31 (`PLAYER_TICKET_LEVEL`)| loading only — `DistanceManager` |
//!   | `UNKNOWN`           | 18    | 32 (`byStatus(status)`)   | loading only — `ServerChunkCache` |
//!   | `DRAGON`            | 6     | 24 (`FULL` − 9)           | **simulates** — `EnderDragonFight` |
//!   | `PLAYER_SIMULATION` | 12    | `31 − simulationDistance` | **simulates** — `DistanceManager` |
//!   | `FORCED`            | 15    | 31 (`FORCED_TICKET_LEVEL`) | **simulates** — `TicketStorage` (`/forceload`) |
//!   | `PORTAL`            | 15    | 30 (`FULL` − 3)           | **simulates** — `Entity` |
//!   | `ENDER_PEARL`       | 14    | 31 (`FULL` − 2)           | **simulates** — `ServerPlayer` |
//!
//!   Paper adds `PLUGIN`, `PLUGIN_TICKET`, `POST_TELEPORT`, `FUTURE_AWAIT`
//!   (`paper-server/patches/sources/TicketType`),
//!   all `FLAG_LOADING | FLAG_SIMULATION`; `PLUGIN_TICKET` uses
//!   `ChunkMap.FORCED_TICKET_LEVEL` (`TicketStorage`,
//!   `addPluginRegionTicket`), so it simulates exactly like `FORCED`.
//! - `ChunkLevel` — `FULL` = 33, `BLOCK_TICKING_LEVEL` = 32,
//!   `ENTITY_TICKING_LEVEL` = 31; `isEntityTicking(level)` is `level <= 31`,
//!   `isBlockTicking(level)` is `level <= 32`.
//! - `ChunkTracker.computeLevelFromNeighbor` (`ChunkTracker`) —
//!   the level spreads one per Chebyshev step, so a chunk at distance `d`
//!   from a ticket of level `l` sits at `l + d`; the tracker keeps the
//!   minimum (`DynamicGraphMinFixedPoint`), and `SimulationChunkTracker`'s
//!   `defaultReturnValue` is 33 (`SimulationChunkTracker`).
//! - `DistanceManager` — `inEntityTickingRange`,
//!   `inBlockTickingRange` (`Level.shouldTickBlocksAt`), and
//!   `forEachEntityTickingChunk` (the domain of `ChunkMap
//!   .forEachBlockTickingChunk`, `ChunkMap`).
//!
//! A ticket of level `l` therefore makes every chunk within Chebyshev radius
//! `32 − l` block-ticking and within `31 − l` entity-ticking, and the answer
//! for a chunk is the minimum over all tickets. [`TicketLevels`] stores that
//! minimum together with the two derived chunk sets, so the per-tick cost is
//! one rebuild per level when a ticket changed and O(1) hash lookups
//! elsewhere — never a per-entity scan over the players.
//!
//! Modelled sources (see [`crate::state::World::refresh_tickets`]):
//! `PLAYER_SIMULATION` (one per player), `FORCED` (`/forceload`),
//! `PLUGIN_TICKET` (the port's `World::force_loaded_mode` residency pins —
//! Meetups/UHC/worldedit jobs), `DRAGON` (the End arena), and the two timed
//! `addTicketWithRadius` kinds (`PORTAL`, `ENDER_PEARL` — [`TimedTicket`]).
//!
//! The timed kinds expire (`Ticket.purgeStaleTickets`, `TicketStorage`):
//! `Ticket.decreaseTicksLeft` (`Ticket`) runs once per tick and
//! `Ticket.isTimedOut` removes the ticket when `ticksLeft < 0`, so
//! a `PORTAL` ticket (timeout 300, `TicketType`) lives 301 ticks and
//! an `ENDER_PEARL` one (timeout 40, `TicketType`) 41. Both carry
//! `FLAG_KEEP_DIMENSION_ACTIVE`, so a level with only a portal or
//! a flying pearl in it stays simulated until they expire — that is the
//! `emptyTime` term in `crate::level::Level::keeps_dimension_active`.

use std::collections::hash_map::Entry;
use std::sync::atomic::{AtomicU64, Ordering};

use mc_data::math::ChunkPos;
use rustc_hash::{FxHashMap, FxHashSet};

/// `ChunkLevel.FULL_CHUNK_LEVEL` (`ChunkLevel`).
pub const FULL_CHUNK_LEVEL: i32 = 33;
/// `ChunkLevel.BLOCK_TICKING_LEVEL` (`ChunkLevel`).
pub const BLOCK_TICKING_LEVEL: i32 = 32;
/// `ChunkLevel.ENTITY_TICKING_LEVEL` (`ChunkLevel`).
pub const ENTITY_TICKING_LEVEL: i32 = 31;
/// `ChunkMap.FORCED_TICKET_LEVEL` — `ChunkLevel.byStatus(ENTITY_TICKING)`
/// (`ChunkMap`); also the level Paper's plugin chunk tickets use.
pub const FORCED_TICKET_LEVEL: i32 = ENTITY_TICKING_LEVEL;
/// Paper `PLUGIN_TICKET` (`TicketStorage`, `addPluginRegionTicket`).
pub const PLUGIN_TICKET_LEVEL: i32 = ENTITY_TICKING_LEVEL;
/// `EnderDragonFight` — `addTicketWithRadius(DRAGON, (0,0), 9)`;
/// `TicketStorage.addTicketWithRadius` places the ticket at
/// `ChunkLevel.byStatus(FULL) − radius` (`TicketStorage`).
pub const DRAGON_TICKET_RADIUS: i32 = 9;
/// `DRAGON` ticket level (`ChunkLevel.byStatus(FULL) − 9`).
pub const DRAGON_TICKET_LEVEL: i32 = FULL_CHUNK_LEVEL - DRAGON_TICKET_RADIUS;

/// `Entity.placePortalTicket` (`Entity`):
/// `addTicketWithRadius(TicketType.PORTAL, ChunkPos.containing(ticketPosition), 3)`,
/// so the ticket sits at `ChunkLevel.byStatus(FULL) − 3` (`TicketStorage`).
pub const PORTAL_TICKET_RADIUS: i32 = 3;
/// `PORTAL` ticket level — `FULL − 3` = 30, the table entry in this module's
/// header (`TicketType`).
pub const PORTAL_TICKET_LEVEL: i32 = FULL_CHUNK_LEVEL - PORTAL_TICKET_RADIUS;
/// `TicketType.PORTAL`'s timeout (`TicketType`).
pub const PORTAL_TICKET_TIMEOUT: i32 = 300;
/// `ServerPlayer.placeEnderPearlTicket` (`ServerPlayer`):
/// `addTicketWithRadius(TicketType.ENDER_PEARL, chunk, 2)`.
pub const ENDER_PEARL_TICKET_RADIUS: i32 = 2;
/// `ENDER_PEARL` ticket level — `FULL − 2` = 31 (`TicketType`).
pub const ENDER_PEARL_TICKET_LEVEL: i32 = FULL_CHUNK_LEVEL - ENDER_PEARL_TICKET_RADIUS;
/// `TicketType.ENDER_PEARL`'s timeout (`TicketType`); the pearl's own
/// timer is set to this minus one (`ServerPlayer`).
pub const ENDER_PEARL_TICKET_TIMEOUT: i32 = 40;

/// One timed `addTicketWithRadius` ticket kind — `PORTAL` or `ENDER_PEARL`.
///
/// Vanilla stores one `Ticket` per `(type, chunk, level)` in
/// `TicketStorage.tickets` (`TicketStorage`) and expires it in
/// `purgeStaleTickets` → `Ticket.decreaseTicksLeft`/`isTimedOut`
/// (`TicketStorage`, `Ticket`). Every chunk of this
/// port's model carries at most one ticket of a kind: `addTicket` on a chunk
/// that already holds the same type and level only calls `resetTicksLeft`
/// (`TicketStorage`), so the map value is that ticket's
/// `ticksLeft`.
///
/// Expiry follows `canTicketExpire` (`TicketStorage`): a timed
/// ticket counts down unless its chunk is resident with an in-flight save.
/// This port marks a chunk clean inside `queue_save` before handing the buffer
/// to the IO pool, so a resident chunk is always "ready for saving" from the
/// ticket's point of view and the countdown runs every purge tick.
#[derive(Default)]
pub struct TimedTickets {
    /// `Ticket.ticketLevel` — `FULL − radius`.
    level: i32,
    /// `TicketType.timeout()`.
    timeout: i32,
    /// Ticket chunk → `Ticket.ticksLeft` (`TicketStorage.tickets`).
    ticks: FxHashMap<ChunkPos, i32>,
}

impl TimedTickets {
    /// `TicketType.PORTAL` (`TicketType`).
    pub fn portal() -> Self {
        Self { level: PORTAL_TICKET_LEVEL, timeout: PORTAL_TICKET_TIMEOUT, ticks: FxHashMap::default() }
    }

    /// `TicketType.ENDER_PEARL` (`TicketType`).
    pub fn ender_pearl() -> Self {
        Self {
            level: ENDER_PEARL_TICKET_LEVEL,
            timeout: ENDER_PEARL_TICKET_TIMEOUT,
            ticks: FxHashMap::default(),
        }
    }

    /// `TicketStorage.addTicketWithRadius`: the ticket's level,
    /// also its loaded radius — every chunk within `FULL − level` Chebyshev
    /// steps is at least `FULL` (`ChunkTracker.computeLevelFromNeighbor`).
    #[inline]
    pub fn level(&self) -> i32 {
        self.level
    }

    /// The chunk radius the ticket loads (`FULL − level`).
    #[inline]
    pub fn radius(&self) -> i32 {
        FULL_CHUNK_LEVEL - self.level
    }

    /// `TicketType.timeout()` — the `ticksLeft` a fresh ticket starts with.
    #[inline]
    pub fn timeout(&self) -> i32 {
        self.timeout
    }

    /// `TicketStorage.addTicket`: place a ticket at `cp`, or
    /// reset the existing one's countdown (`resetTicksLeft`).
    /// Returns whether the map gained a chunk (the snapshot's inputs changed).
    pub fn place(&mut self, cp: ChunkPos) -> bool {
        match self.ticks.entry(cp) {
            Entry::Occupied(mut e) => {
                e.insert(self.timeout);
                false
            }
            Entry::Vacant(v) => {
                v.insert(self.timeout);
                true
            }
        }
    }

    /// `TicketStorage.purgeStaleTickets`: every ticket loses one
    /// tick and is removed once `isTimedOut` (`ticksLeft < 0`, `Ticket`).
    pub fn purge(&mut self) {
        self.ticks.retain(|_, left| {
            *left -= 1;
            *left >= 0
        });
    }

    /// No ticket is live — the level no longer keeps itself active
    /// (`TicketStorage.shouldKeepDimensionActive`).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ticks.is_empty()
    }

    /// Number of live tickets (one per ticket chunk).
    #[inline]
    pub fn len(&self) -> usize {
        self.ticks.len()
    }

    /// The live ticket chunks.
    #[inline]
    pub fn chunks(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.ticks.keys().copied()
    }

    /// `ticksLeft` of the ticket at `cp`, if one is live.
    #[inline]
    pub fn ticks_left(&self, cp: ChunkPos) -> Option<i32> {
        self.ticks.get(&cp).copied()
    }

    /// Whether `pos` lies in the loaded radius of a live ticket — the chunks
    /// `addTicketWithRadius` keeps resident (`ChunkMap.updateChunkScheduling`).
    ///
    /// The scan is over live tickets only, which are few (a `PORTAL` ticket
    /// per arrival for 300 ticks, an `ENDER_PEARL` per flight for 40); the
    /// empty case short-circuits before the loop.
    pub fn covers(&self, pos: ChunkPos) -> bool {
        if self.ticks.is_empty() {
            return false;
        }
        let r = self.radius();
        self.ticks.keys().any(|c| {
            (pos.x - c.x).abs().max((pos.z - c.z).abs()) <= r
        })
    }
}

/// Timed player-quit chunk unload delay tickets (`paper-world/chunks/delay-chunk-unloads-by`).
///
/// Each entry pins a departing player's chunk centre at the player's simulation
/// ticket level (`player_ticket_level(sim_distance)`) for `delay_ticks` ticks,
/// keeping those chunks entity-ticking so hostile mobs run `checkDespawn` after
/// disconnect without per-tick O(players²) scans.
#[derive(Default)]
pub struct UnloadDelayTickets {
    /// Ticket chunk centre -> `(ticks_left, base_level)`.
    ticks: FxHashMap<ChunkPos, (i32, i32)>,
}

impl UnloadDelayTickets {
    /// Place or refresh a quit-grace ticket at `cp` with simulation `base_level`
    /// and `timeout` ticks. Returns `true` when the ticket map gained a new chunk
    /// or lowered an existing chunk's level.
    pub fn place(&mut self, cp: ChunkPos, base_level: i32, timeout: i32) -> bool {
        if timeout <= 0 {
            return false;
        }
        match self.ticks.entry(cp) {
            Entry::Occupied(mut e) => {
                let (left, lvl) = e.get_mut();
                let lowered = base_level < *lvl;
                if lowered {
                    *lvl = base_level;
                }
                if timeout > *left {
                    *left = timeout;
                }
                lowered
            }
            Entry::Vacant(v) => {
                v.insert((timeout, base_level));
                true
            }
        }
    }

    /// Decrement every active quit-grace ticket by one tick and drop expired ones.
    pub fn purge(&mut self) {
        self.ticks.retain(|_, (left, _)| {
            *left -= 1;
            *left >= 0
        });
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ticks.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ticks.len()
    }

    #[inline]
    pub fn entries(&self) -> impl Iterator<Item = (ChunkPos, i32)> + '_ {
        self.ticks.iter().map(|(&cp, &(_, level))| (cp, level))
    }

    #[inline]
    pub fn ticks_left(&self, cp: ChunkPos) -> Option<i32> {
        self.ticks.get(&cp).map(|&(left, _)| left)
    }

    /// Whether `pos` lies inside any active quit-grace ticket's loaded (`FULL`) radius.
    pub fn covers(&self, pos: ChunkPos) -> bool {
        if self.ticks.is_empty() {
            return false;
        }
        self.ticks.iter().any(|(c, &(_, level))| {
            let r = FULL_CHUNK_LEVEL - level;
            r >= 0 && (pos.x - c.x).abs().max((pos.z - c.z).abs()) <= r
        })
    }

    /// Whether `pos` lies inside any active quit-grace ticket's `ENTITY_TICKING` radius.
    pub fn covers_entity_ticking(&self, pos: ChunkPos) -> bool {
        if self.ticks.is_empty() {
            return false;
        }
        self.ticks.iter().any(|(c, &(_, level))| {
            let r = ENTITY_TICKING_LEVEL - level;
            r >= 0 && (pos.x - c.x).abs().max((pos.z - c.z).abs()) <= r
        })
    }
}

/// `DistanceManager.getPlayerTicketLevel` (`DistanceManager`):
/// `max(0, ENTITY_TICKING − simulationDistance)`.
#[inline]
pub const fn player_ticket_level(simulation_distance: i32) -> i32 {
    let level = ENTITY_TICKING_LEVEL - simulation_distance;
    if level < 0 {
        0
    } else {
        level
    }
}

/// The ticket sets of one level that feed the simulation tracker.
///
/// Borrowed rather than owned so [`crate::state::World::refresh_tickets`] can
/// pass them out of its own fields without cloning a potentially large
/// `/forceload` or plugin-pin set every tick.
#[derive(Clone, Copy)]
pub struct TicketSources<'a> {
    /// `TicketType.FORCED` — `/forceload` (`World::force_loaded`).
    pub forced: &'a FxHashSet<ChunkPos>,
    /// Paper `TicketType.PLUGIN_TICKET` — the port's residency pins
    /// (`World::force_loaded_mode`).
    pub plugin: &'a FxHashSet<ChunkPos>,
    /// `TicketType.DRAGON` — the arena chunks (`World::dragon_ticket`).
    pub dragon: &'a FxHashSet<ChunkPos>,
    /// Centre of the dragon ticket (`addTicketWithRadius`'s `center`).
    pub dragon_center: Option<ChunkPos>,
    /// `TicketType.PORTAL` — level 30 (`World::portal_tickets`).
    pub portal: &'a TimedTickets,
    /// `TicketType.ENDER_PEARL` — level 31 (`World::ender_pearl_tickets`).
    pub ender_pearl: &'a TimedTickets,
    /// Paper `delay-chunk-unloads-by` quit-grace tickets (`World::unload_delay_tickets`).
    pub unload_delay: &'a UnloadDelayTickets,
}

static NEXT_TICKET_CACHE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_ticket_cache_id() -> u64 {
    loop {
        let id = NEXT_TICKET_CACHE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[cfg(any(test, not(all(windows, target_env = "gnu"))))]
mod ticket_tls_cache {
    use std::cell::Cell;

    use mc_data::math::ChunkPos;

    pub(super) const CACHE_LEN: usize = 256;

    #[derive(Clone, Copy)]
    pub(super) struct CacheEntry {
        pub cache_id: u64,
        pub generation: u64,
        pub pos: ChunkPos,
        pub level: u8,
    }

    impl CacheEntry {
        pub const EMPTY: Self = Self {
            cache_id: 0,
            generation: 0,
            pos: ChunkPos::new(0, 0),
            level: u8::MAX,
        };
    }

    #[inline]
    pub(super) const fn cache_idx(pos: ChunkPos) -> usize {
        ((pos.x as usize) & 15) | (((pos.z as usize) & 15) << 4)
    }

    thread_local! {
        /// Per-thread 16×16 direct-mapped ticket-level cache tagged by
        /// `(cache_id, generation)` so [`super::TicketLevels`] stays `Sync`
        /// with zero atomics on reads.
        pub(super) static TICKET_CACHE: [Cell<CacheEntry>; CACHE_LEN] =
            const { [const { Cell::new(CacheEntry::EMPTY) }; CACHE_LEN] };
    }
}

/// The per-chunk simulation ticket level of one level, as a snapshot.
///
/// Only chunks below `FULL` are stored; everything else reads
/// `FULL_CHUNK_LEVEL`, mirroring `SimulationChunkTracker`'s
/// `defaultReturnValue(33)` (`SimulationChunkTracker`).
pub struct TicketLevels {
    /// Chunk → lowest simulation ticket level (`SimulationChunkTracker.chunks`).
    levels: FxHashMap<ChunkPos, u8>,
    /// The entity-ticking chunks (`level <= 31`), in `(x, z)` order —
    /// `DistanceManager.forEachEntityTickingChunk`
    /// (`DistanceManager`).
    entity_ticking: Vec<ChunkPos>,
    /// The block-ticking chunks (`level <= 32`), in `(x, z)` order — the
    /// domain of `LevelTicks.tickCheck` (`ServerLevel`).
    block_ticking: Vec<ChunkPos>,
    /// Player chunks of the last refresh (the `PLAYER_SIMULATION` sources).
    players: Vec<ChunkPos>,
    /// Fingerprint of the inputs the snapshot was built from. Order
    /// independent, so a re-ordered player list or a re-hashed set does not
    /// force a rebuild.
    print: u64,
    /// Whether `print`/`levels` describe a real snapshot yet.
    built: bool,
    /// Unique non-zero id for per-thread TLS cache tagging across worlds.
    #[cfg_attr(all(windows, target_env = "gnu"), allow(dead_code))]
    cache_id: u64,
    /// Monotonic rebuild generation (never `0`), bumped in [`Self::rebuild`]
    /// so every thread's TLS cache invalidates in O(1) without atomics on reads.
    generation: u64,
    /// Sorted, deduplicated player chunk positions from the previous snapshot
    /// (enables O(moved) incremental diff when isolated players cross chunks).
    last_players: Vec<ChunkPos>,
    last_sim_dist: i32,
    last_players_only: bool,
}

const _: () = {
    fn assert_sync<T: Sync>() {}
    let _ = assert_sync::<TicketLevels>;
};

impl Default for TicketLevels {
    fn default() -> Self {
        Self {
            levels: FxHashMap::default(),
            entity_ticking: Vec::new(),
            block_ticking: Vec::new(),
            players: Vec::new(),
            print: 0,
            built: false,
            cache_id: next_ticket_cache_id(),
            generation: 1,
            last_players: Vec::new(),
            last_sim_dist: -1,
            last_players_only: false,
        }
    }
}

impl TicketLevels {
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
    }

    #[cfg(any(test, not(all(windows, target_env = "gnu"))))]
    #[inline]
    fn level_via_tls(&self, pos: ChunkPos) -> i32 {
        let idx = ticket_tls_cache::cache_idx(pos);
        ticket_tls_cache::TICKET_CACHE.with(|cache| {
            let e = cache[idx].get();
            if e.cache_id == self.cache_id && e.generation == self.generation && e.pos == pos {
                return i32::from(e.level);
            }
            let lvl = match self.levels.get(&pos) {
                Some(&l) => l,
                None => FULL_CHUNK_LEVEL as u8,
            };
            cache[idx].set(ticket_tls_cache::CacheEntry {
                cache_id: self.cache_id,
                generation: self.generation,
                pos,
                level: lvl,
            });
            i32::from(lvl)
        })
    }

    /// The simulation ticket level at `pos` (`SimulationChunkTracker.getLevel`
    /// via `DistanceManager.getChunkLevel(key, true)`).
    #[inline]
    pub fn level(&self, pos: ChunkPos) -> i32 {
        #[cfg(not(all(windows, target_env = "gnu")))]
        {
            self.level_via_tls(pos)
        }
        #[cfg(all(windows, target_env = "gnu"))]
        {
            match self.levels.get(&pos) {
                Some(&l) => i32::from(l),
                None => FULL_CHUNK_LEVEL,
            }
        }
    }

    /// `ChunkLevel.isEntityTicking` (`ChunkLevel`) —
    /// `DistanceManager.inEntityTickingRange` (`DistanceManager`).
    #[inline]
    pub fn is_entity_ticking(&self, pos: ChunkPos) -> bool {
        self.level(pos) <= ENTITY_TICKING_LEVEL
    }

    /// `ChunkLevel.isBlockTicking` (`ChunkLevel`) —
    /// `DistanceManager.inBlockTickingRange` (`DistanceManager`),
    /// i.e. `Level.shouldTickBlocksAt`.
    #[inline]
    pub fn is_block_ticking(&self, pos: ChunkPos) -> bool {
        self.level(pos) <= BLOCK_TICKING_LEVEL
    }

    /// The entity-ticking chunk set in `(x, z)` order.
    #[inline]
    pub fn entity_ticking(&self) -> &[ChunkPos] {
        &self.entity_ticking
    }

    /// Whether a ticket keeps `pos` resident: its level is `FULL` or better (`level <= 33`). A
    /// chunk outside every ticket reads the default 33 and is not recorded, so `holds` is false.
    #[inline]
    pub fn holds(&self, pos: ChunkPos) -> bool {
        self.levels.contains_key(&pos)
    }

    /// The block-ticking chunk set in `(x, z)` order.
    #[inline]
    pub fn block_ticking(&self) -> &[ChunkPos] {
        &self.block_ticking
    }

    /// Rebuild the snapshot when its inputs changed. When nothing changed this
    /// is one fingerprint pass over the player chunks and the level's ticket
    /// sets — no map rebuild, no allocation.
    pub fn refresh(
        &mut self,
        src: &TicketSources<'_>,
        players: impl Iterator<Item = ChunkPos>,
        simulation_distance: i32,
    ) {
        self.players.clear();
        self.players.extend(players);
        let print = fingerprint(src, &self.players, simulation_distance);
        if self.built && print == self.print {
            return;
        }
        // Hand the player buffer over so `rebuild` can deduplicate and read it
        // while taking `&mut self`; it goes back (same allocation).
        let mut players = std::mem::take(&mut self.players);
        players.sort_unstable();
        players.dedup();
        let players_only = src.forced.is_empty()
            && src.plugin.is_empty()
            && src.dragon.is_empty()
            && src.portal.is_empty()
            && src.ender_pearl.is_empty()
            && src.unload_delay.is_empty();
        if !(self.built
            && self.last_players_only
            && players_only
            && self.last_sim_dist == simulation_distance
            && self.try_incremental_player_diff(&players, simulation_distance))
        {
            self.rebuild(src, &players, simulation_distance);
        }
        self.last_players.clear();
        self.last_players.extend_from_slice(&players);
        self.last_sim_dist = simulation_distance;
        self.last_players_only = players_only;
        self.players = players;
        self.print = print;
        self.built = true;
    }

    /// O(moved) incremental update when only isolated players changed chunk and
    /// no non-player tickets are active. Returns `true` when applied.
    fn try_incremental_player_diff(&mut self, players: &[ChunkPos], simulation_distance: i32) -> bool {
        let player_level = player_ticket_level(simulation_distance);
        let radius = FULL_CHUNK_LEVEL - player_level;
        if radius < 0 {
            return false;
        }
        let span = 2 * radius;
        let old = &self.last_players;
        let mut removed: Vec<ChunkPos> = Vec::new();
        let mut added: Vec<ChunkPos> = Vec::new();
        let (mut i, mut j) = (0usize, 0usize);
        while i < old.len() && j < players.len() {
            match old[i].cmp(&players[j]) {
                std::cmp::Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    removed.push(old[i]);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    added.push(players[j]);
                    j += 1;
                }
            }
        }
        removed.extend_from_slice(&old[i..]);
        added.extend_from_slice(&players[j..]);
        if removed.is_empty() && added.is_empty() {
            return true;
        }
        // If many players moved at once, full rebuild is simpler and faster.
        if (removed.len() + added.len()) * 4 > players.len().max(1) {
            return false;
        }
        // Every removed player must have been strictly disjoint from all other
        // previous players (`Chebyshev > 2*radius`), and every added player must
        // be strictly disjoint from all other current players.
        let disjoint_in = |target: ChunkPos, set: &[ChunkPos]| -> bool {
            for &q in set {
                if q == target {
                    continue;
                }
                if (q.x - target.x).abs() <= span && (q.z - target.z).abs() <= span {
                    return false;
                }
            }
            true
        };
        if !removed.iter().all(|&p| disjoint_in(p, old))
            || !added.iter().all(|&p| disjoint_in(p, players))
        {
            return false;
        }

        self.bump_generation();
        for &old_p in &removed {
            for dx in -radius..=radius {
                let x = old_p.x.saturating_add(dx);
                for dz in -radius..=radius {
                    let pos = ChunkPos::new(x, old_p.z.saturating_add(dz));
                    self.levels.remove(&pos);
                }
            }
        }
        for &new_p in &added {
            self.stamp(new_p, player_level);
        }

        let r_ent = ENTITY_TICKING_LEVEL - player_level;
        if r_ent >= 0 {
            if !removed.is_empty() {
                self.entity_ticking.retain(|cp| {
                    !removed
                        .iter()
                        .any(|o| (cp.x - o.x).abs() <= r_ent && (cp.z - o.z).abs() <= r_ent)
                });
            }
            for &new_p in &added {
                for dx in -r_ent..=r_ent {
                    let x = new_p.x.saturating_add(dx);
                    for dz in -r_ent..=r_ent {
                        self.entity_ticking
                            .push(ChunkPos::new(x, new_p.z.saturating_add(dz)));
                    }
                }
            }
            self.entity_ticking.sort_unstable();
        }

        let r_blk = BLOCK_TICKING_LEVEL - player_level;
        if r_blk >= 0 {
            if !removed.is_empty() {
                self.block_ticking.retain(|cp| {
                    !removed
                        .iter()
                        .any(|o| (cp.x - o.x).abs() <= r_blk && (cp.z - o.z).abs() <= r_blk)
                });
            }
            for &new_p in &added {
                for dx in -r_blk..=r_blk {
                    let x = new_p.x.saturating_add(dx);
                    for dz in -r_blk..=r_blk {
                        self.block_ticking
                            .push(ChunkPos::new(x, new_p.z.saturating_add(dz)));
                    }
                }
            }
            self.block_ticking.sort_unstable();
        }
        true
    }

    fn rebuild(&mut self, src: &TicketSources<'_>, players: &[ChunkPos], simulation_distance: i32) {
        self.levels.clear();
        self.bump_generation();
        // `PLAYER_SIMULATION`: `DistanceManager.addPlayer` stamps one ticket at
        // the player's chunk with `getPlayerTicketLevel()`.
        let player_level = player_ticket_level(simulation_distance);
        for &pc in players {
            self.stamp(pc, player_level);
        }
        // `FORCED` (`/forceload`, `TicketStorage`) and Paper's
        // `PLUGIN_TICKET` residency pins — both at `FORCED_TICKET_LEVEL`.
        for &cp in src.forced {
            self.stamp(cp, FORCED_TICKET_LEVEL);
        }
        for &cp in src.plugin {
            self.stamp(cp, PLUGIN_TICKET_LEVEL);
        }
        // `DRAGON`: level 24 at the centre, rising one per chunk outwards, so
        // the arena is entity-ticking within 7 chunks and block-ticking within
        // 8 (`EnderDragonFight`, `ChunkTracker`).
        if let Some(center) = src.dragon_center {
            for &cp in src.dragon {
                let d = (cp.x - center.x).abs().max((cp.z - center.z).abs());
                self.stamp(cp, DRAGON_TICKET_LEVEL + d);
            }
        }
        // `PORTAL` (level 30, `TicketType`) and `ENDER_PEARL` (level
        // 31) — both `addTicketWithRadius` tickets
        // (`Entity`, `ServerPlayer`), so the level spreads
        // one per Chebyshev step outwards from the ticket chunk.
        let portal_level = src.portal.level();
        for cp in src.portal.chunks() {
            self.stamp(cp, portal_level);
        }
        let pearl_level = src.ender_pearl.level();
        for cp in src.ender_pearl.chunks() {
            self.stamp(cp, pearl_level);
        }
        for (cp, level) in src.unload_delay.entries() {
            self.stamp(cp, level);
        }
        self.entity_ticking.clear();
        self.block_ticking.clear();
        for (&cp, &level) in &self.levels {
            let level = i32::from(level);
            if level <= BLOCK_TICKING_LEVEL {
                self.block_ticking.push(cp);
            }
            if level <= ENTITY_TICKING_LEVEL {
                self.entity_ticking.push(cp);
            }
        }
        self.entity_ticking.sort_unstable();
        self.block_ticking.sort_unstable();
    }

    /// Stamp `base_level + Chebyshev distance` on every chunk the ticket reaches
    /// (level ≤ `FULL_CHUNK_LEVEL`), keeping the lowest level — the minimum propagation of
    /// `ChunkTracker` (`ChunkTracker`). Level 33 is recorded too: a chunk there is
    /// loaded but not ticking, and a ticket keeps it resident (`ChunkLevel.isLoaded`).
    fn stamp(&mut self, center: ChunkPos, base_level: i32) {
        let radius = FULL_CHUNK_LEVEL - base_level;
        if radius < 0 {
            return;
        }
        for dx in -radius..=radius {
            let x = center.x.saturating_add(dx);
            let dx = dx.abs();
            for dz in -radius..=radius {
                let level = (base_level + dx.max(dz.abs())) as u8;
                let pos = ChunkPos::new(x, center.z.saturating_add(dz));
                match self.levels.entry(pos) {
                    Entry::Occupied(mut e) => {
                        if level < *e.get() {
                            e.insert(level);
                        }
                    }
                    Entry::Vacant(v) => {
                        v.insert(level);
                    }
                }
            }
        }
    }
}

/// Order-independent fingerprint of the snapshot's inputs.
fn fingerprint(src: &TicketSources<'_>, players: &[ChunkPos], simulation_distance: i32) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = mix(h, u64::from(simulation_distance as u32));
    let mut player_sum = 0u64;
    for &cp in players {
        player_sum = player_sum.wrapping_add(chunk_hash(cp));
    }
    h = mix(h, player_sum);
    h = mix(h, players.len() as u64);
    h = mix(h, set_hash(src.forced));
    h = mix(h, src.forced.len() as u64);
    h = mix(h, set_hash(src.plugin));
    h = mix(h, src.plugin.len() as u64);
    h = mix(h, set_hash(src.dragon));
    h = mix(h, src.dragon_center.map_or(0, chunk_hash));
    h = mix(h, timed_hash(src.portal));
    h = mix(h, timed_hash(src.ender_pearl));
    h = mix(h, unload_delay_hash(src.unload_delay));
    h
}

fn unload_delay_hash(t: &UnloadDelayTickets) -> u64 {
    let mut acc = 0u64;
    let mut n = 0u64;
    for (&cp, &(_, level)) in &t.ticks {
        acc = acc.wrapping_add(mix(chunk_hash(cp), u64::from(level as u32)));
        n += 1;
    }
    mix(acc, n)
}

/// Order-independent hash of a timed ticket map's *chunk set*. The
/// `ticksLeft` countdown is deliberately outside the fingerprint: the stamped
/// chunk levels do not depend on it, so an expiring ticket only rebuilds the
/// snapshot on the tick it disappears.
fn timed_hash(t: &TimedTickets) -> u64 {
    let mut acc = 0u64;
    let mut n = 0u64;
    for &cp in t.ticks.keys() {
        acc = acc.wrapping_add(chunk_hash(cp));
        n += 1;
    }
    mix(acc, n)
}

fn set_hash(set: &FxHashSet<ChunkPos>) -> u64 {
    let mut acc = 0u64;
    for &cp in set {
        acc = acc.wrapping_add(chunk_hash(cp));
    }
    acc
}

#[inline]
fn chunk_hash(cp: ChunkPos) -> u64 {
    let mut z = (u64::from(cp.x as u32) << 32) | u64::from(cp.z as u32);
    z ^= z >> 33;
    z = z.wrapping_mul(0xff51_afd7_ed55_8ccd);
    z ^ (z >> 33)
}

#[inline]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0000_0100_0000_01b3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_sets() -> (FxHashSet<ChunkPos>, FxHashSet<ChunkPos>, FxHashSet<ChunkPos>) {
        Default::default()
    }

    fn levels_for(players: &[ChunkPos], sim: i32) -> TicketLevels {
        let (f, p, d) = empty_sets();
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, players.iter().copied(), sim);
        t
    }

    /// `DistanceManager.getPlayerTicketLevel` + `ChunkLevel.isEntityTicking`:
    /// a player's simulation square is exactly `simulation_distance` chunks,
    /// Chebyshev, and the block-ticking square one chunk larger.
    #[test]
    fn player_simulation_is_a_chebyshev_square() {
        let t = levels_for(&[ChunkPos::new(0, 0)], 3);
        assert_eq!(t.level(ChunkPos::new(0, 0)), ENTITY_TICKING_LEVEL - 3);
        assert!(t.is_entity_ticking(ChunkPos::new(3, 3)));
        assert!(!t.is_entity_ticking(ChunkPos::new(4, 0)));
        assert!(t.is_block_ticking(ChunkPos::new(4, 0)));
        assert!(!t.is_block_ticking(ChunkPos::new(5, 0)));
        assert_eq!(t.level(ChunkPos::new(9, 9)), FULL_CHUNK_LEVEL);
        assert_eq!(t.entity_ticking().len(), 49);
        assert_eq!(t.block_ticking().len(), 81);
    }

    /// `simulation_distance = 0` leaves only the player's own chunk
    /// entity-ticking (`getPlayerTicketLevel` → 31).
    #[test]
    fn zero_simulation_ticks_only_the_player_chunk() {
        let t = levels_for(&[ChunkPos::new(7, -2)], 0);
        assert!(t.is_entity_ticking(ChunkPos::new(7, -2)));
        assert!(!t.is_entity_ticking(ChunkPos::new(8, -2)));
        assert!(t.is_block_ticking(ChunkPos::new(8, -2)));
    }

    /// Two players' squares merge — the minimum over the tickets.
    #[test]
    fn player_squares_merge() {
        let t = levels_for(&[ChunkPos::new(0, 0), ChunkPos::new(20, 0)], 2);
        assert!(t.is_entity_ticking(ChunkPos::new(2, 0)));
        assert!(!t.is_entity_ticking(ChunkPos::new(3, 0)));
        assert!(t.is_entity_ticking(ChunkPos::new(20, -2)));
    }

    /// A `/forceload`ed chunk (`FORCED_TICKET_LEVEL` = 31) ticks entities at
    /// its own position and blocks one chunk further out, with no player
    /// anywhere.
    #[test]
    fn forced_ticket_is_entity_ticking_at_its_chunk_only() {
        let (f, p, d) = empty_sets();
        let mut f = f;
        f.insert(ChunkPos::new(40, 40));
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, std::iter::empty(), 10);
        assert_eq!(t.level(ChunkPos::new(40, 40)), FORCED_TICKET_LEVEL);
        assert!(t.is_entity_ticking(ChunkPos::new(40, 40)));
        assert!(!t.is_entity_ticking(ChunkPos::new(41, 40)));
        assert!(t.is_block_ticking(ChunkPos::new(41, 41)));
        assert_eq!(t.entity_ticking(), &[ChunkPos::new(40, 40)]);
        assert_eq!(t.block_ticking().len(), 9);
    }

    /// Paper plugin tickets (`World::force_loaded_mode`) sit at the forced
    /// level, so they make their own chunk entity-ticking.
    #[test]
    fn plugin_ticket_is_entity_ticking_at_its_chunk() {
        let (f, p, d) = empty_sets();
        let mut p = p;
        p.insert(ChunkPos::new(-3, 5));
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, std::iter::empty(), 2);
        assert!(t.is_entity_ticking(ChunkPos::new(-3, 5)));
        assert!(!t.is_entity_ticking(ChunkPos::new(-2, 5)));
    }

    /// The dragon ticket is level 24 at the centre, so the arena ticks entities
    /// within 7 chunks and blocks within 8 (`EnderDragonFight`).
    #[test]
    fn dragon_ticket_falls_off_with_distance() {
        let (f, p, mut d) = empty_sets();
        for dx in -DRAGON_TICKET_RADIUS..=DRAGON_TICKET_RADIUS {
            for dz in -DRAGON_TICKET_RADIUS..=DRAGON_TICKET_RADIUS {
                d.insert(ChunkPos::new(dx, dz));
            }
        }
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: Some(ChunkPos::new(0, 0)),
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, std::iter::empty(), 10);
        assert_eq!(t.level(ChunkPos::new(0, 0)), DRAGON_TICKET_LEVEL);
        assert!(t.is_entity_ticking(ChunkPos::new(7, 7)));
        assert!(!t.is_entity_ticking(ChunkPos::new(8, 0)));
        assert!(t.is_block_ticking(ChunkPos::new(8, 8)));
        assert!(!t.is_block_ticking(ChunkPos::new(9, 0)));
    }

    /// The snapshot is rebuilt only when its inputs change: an unchanged
    /// refresh keeps the same sets, a moved player rebuilds them.
    #[test]
    fn refresh_is_fingerprint_guarded() {
        let (f, p, d) = empty_sets();
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, [ChunkPos::new(0, 0)].into_iter(), 2);
        assert!(t.is_entity_ticking(ChunkPos::new(2, 2)));
        t.refresh(&src, [ChunkPos::new(0, 0)].into_iter(), 2);
        assert!(t.is_entity_ticking(ChunkPos::new(2, 2)));
        t.refresh(&src, [ChunkPos::new(50, 0)].into_iter(), 2);
        assert!(!t.is_entity_ticking(ChunkPos::new(2, 2)));
        assert!(t.is_entity_ticking(ChunkPos::new(52, 2)));
    }

    /// A `/forceload` added between refreshes widens the set; removing it
    /// narrows it back.
    #[test]
    fn refresh_picks_up_ticket_changes() {
        let (mut f, p, d) = empty_sets();
        let mut t = TicketLevels::default();
        {
            let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
            t.refresh(&src, std::iter::empty(), 2);
        }
        assert!(!t.is_entity_ticking(ChunkPos::new(9, 9)));
        f.insert(ChunkPos::new(9, 9));
        {
            let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
            t.refresh(&src, std::iter::empty(), 2);
        }
        assert!(t.is_entity_ticking(ChunkPos::new(9, 9)));
        f.clear();
        {
            let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
            t.refresh(&src, std::iter::empty(), 2);
        }
        assert!(!t.is_entity_ticking(ChunkPos::new(9, 9)));
    }

    /// `TicketType.PORTAL` (`TicketType`): level 30, so the ticket's
    /// own chunk is entity-ticking (30 ≤ 31) and its block-ticking square is
    /// `32 − 30 = 2` chunks — one chunk wider than an `ENDER_PEARL` ticket.
    #[test]
    fn portal_ticket_is_level_30_with_a_two_chunk_block_square() {
        let (f, p, d) = empty_sets();
        let (mut portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        assert_eq!(portal.level(), 30, "FULL(33) − radius(3)");
        assert_eq!(portal.radius(), 3);
        portal.place(ChunkPos::new(100, 100));
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, std::iter::empty(), 10);
        assert_eq!(t.level(ChunkPos::new(100, 100)), PORTAL_TICKET_LEVEL);
        assert_eq!(t.level(ChunkPos::new(100, 100)), 30);
        // `31 − 30 = 1`, so entity-ticking out to one chunk.
        assert!(t.is_entity_ticking(ChunkPos::new(101, 101)));
        assert!(!t.is_entity_ticking(ChunkPos::new(102, 100)));
        // `32 − 30 = 2`, block-ticking out to two.
        assert!(t.is_block_ticking(ChunkPos::new(102, 102)));
        assert!(!t.is_block_ticking(ChunkPos::new(103, 100)));
    }

    /// `TicketType.ENDER_PEARL` (`TicketType`): level 31, so only its
    /// own chunk is entity-ticking and one chunk out is block-ticking.
    #[test]
    fn ender_pearl_ticket_is_level_31_with_a_one_chunk_block_square() {
        let (f, p, d) = empty_sets();
        let (portal, mut pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        assert_eq!(pearl.level(), 31, "FULL(33) − radius(2)");
        assert_eq!(pearl.radius(), 2);
        pearl.place(ChunkPos::new(-7, 12));
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        let mut t = TicketLevels::default();
        t.refresh(&src, std::iter::empty(), 10);
        assert_eq!(t.level(ChunkPos::new(-7, 12)), ENDER_PEARL_TICKET_LEVEL);
        assert!(t.is_entity_ticking(ChunkPos::new(-7, 12)));
        assert!(!t.is_entity_ticking(ChunkPos::new(-6, 12)));
        assert!(t.is_block_ticking(ChunkPos::new(-6, 13)));
        assert!(!t.is_block_ticking(ChunkPos::new(-5, 12)));
    }

    /// `Ticket.decreaseTicksLeft`/`isTimedOut` (`Ticket`) through
    /// `purgeStaleTickets` (`TicketStorage`): a fresh `PORTAL`
    /// ticket lives `timeout + 1` purge passes (300 → 301) and an
    /// `ENDER_PEARL` one `40 + 1` — the countdown reaches `-1` before the
    /// removal, so the ticket is live on the tick it reads 0.
    #[test]
    fn ticket_expiry_timings_match_vanilla_timeouts() {
        assert_eq!(PORTAL_TICKET_TIMEOUT, 300, "TicketType");
        assert_eq!(ENDER_PEARL_TICKET_TIMEOUT, 40, "TicketType");
        let cp = ChunkPos::new(3, 4);
        let mut portal = TimedTickets::portal();
        portal.place(cp);
        assert_eq!(portal.ticks_left(cp), Some(300), "a new Ticket starts at type.timeout()");
        for i in 1..=300 {
            portal.purge();
            assert_eq!(portal.ticks_left(cp), Some(300 - i), "pass {i}");
        }
        assert_eq!(portal.ticks_left(cp), Some(0), "0 is still live (isTimedOut is < 0)");
        portal.purge();
        assert_eq!(portal.ticks_left(cp), None, "301st pass: ticksLeft −1 → isTimedOut");
        assert!(portal.is_empty());

        let mut pearl = TimedTickets::ender_pearl();
        pearl.place(cp);
        for _ in 0..40 {
            pearl.purge();
        }
        assert_eq!(pearl.ticks_left(cp), Some(0));
        pearl.purge();
        assert_eq!(pearl.ticks_left(cp), None, "41st pass");
    }

    /// `TicketStorage.addTicket`'s same-type-and-level arm
    /// (`TicketStorage`): re-placing an existing ticket resets
    /// `ticksLeft` instead of adding a second one, so an ender pearl that
    /// re-registers every tick never expires while it flies.
    #[test]
    fn replacing_a_ticket_resets_its_countdown() {
        let cp = ChunkPos::new(9, -9);
        let mut pearl = TimedTickets::ender_pearl();
        assert!(pearl.place(cp), "the first place adds the ticket");
        for _ in 0..30 {
            pearl.purge();
        }
        assert_eq!(pearl.ticks_left(cp), Some(10));
        assert!(!pearl.place(cp), "the second place only resets");
        assert_eq!(pearl.ticks_left(cp), Some(40));
        assert_eq!(pearl.len(), 1, "still one ticket, not two");
        for _ in 0..20 {
            pearl.purge();
        }
        assert_eq!(pearl.ticks_left(cp), Some(20), "the reset bought 30 more passes");
    }

    /// A live ticket whose chunk is covered keeps the chunk ticking; once it
    /// expires the snapshot returns to `FULL` — `TicketLevels::refresh`
    /// fingerprints the ticket *set*, so the removal rebuilds the map.
    #[test]
    fn an_expired_ticket_leaves_the_snapshot() {
        let (f, p, d) = empty_sets();
        let cp = ChunkPos::new(50, 50);
        let mut portal = TimedTickets::portal();
        let pearl = TimedTickets::ender_pearl();
        portal.place(cp);
        let unload_delay = UnloadDelayTickets::default();
        let mut t = TicketLevels::default();
        {
            let src = TicketSources {
                forced: &f,
                plugin: &p,
                dragon: &d,
                dragon_center: None,
                portal: &portal,
                ender_pearl: &pearl,
                unload_delay: &unload_delay,
            };
            t.refresh(&src, std::iter::empty(), 2);
        }
        assert!(t.is_entity_ticking(cp));
        for _ in 0..=PORTAL_TICKET_TIMEOUT {
            portal.purge();
        }
        assert!(portal.is_empty());
        {
            let src = TicketSources {
                forced: &f,
                plugin: &p,
                dragon: &d,
                dragon_center: None,
                portal: &portal,
                ender_pearl: &pearl,
                unload_delay: &unload_delay,
            };
            t.refresh(&src, std::iter::empty(), 2);
        }
        assert!(!t.is_entity_ticking(cp), "the expired ticket no longer simulates");
        assert!(!t.is_block_ticking(cp));
        assert_eq!(t.level(cp), FULL_CHUNK_LEVEL);
    }

    /// A `PORTAL` ticket's loaded radius (`addTicketWithRadius`, radius 3,
    /// `Entity`) and an `ENDER_PEARL`'s (radius 2,
    /// `ServerPlayer`) decide residency, not ticking.
    #[test]
    fn ticket_radius_matches_add_ticket_with_radius() {
        let mut portal = TimedTickets::portal();
        portal.place(ChunkPos::new(0, 0));
        assert!(portal.covers(ChunkPos::new(3, 3)));
        assert!(!portal.covers(ChunkPos::new(4, 0)));
        let mut pearl = TimedTickets::ender_pearl();
        pearl.place(ChunkPos::new(0, 0));
        assert!(pearl.covers(ChunkPos::new(2, -2)));
        assert!(!pearl.covers(ChunkPos::new(3, 0)));
    }

    /// The 4×4 `level` cache must invalidate on rebuild when tickets move or clear,
    /// and duplicate player chunks must produce the exact same snapshot.
    #[test]
    fn level_cache_invalidates_on_refresh_and_dedup_players_matches() {
        let mut t = levels_for(&[ChunkPos::new(0, 0)], 2);
        // Prime both hit and miss cache slots across a 4x4 window.
        assert_eq!(t.level(ChunkPos::new(0, 0)), 29);
        assert_eq!(t.level(ChunkPos::new(2, 2)), 31);
        assert_eq!(t.level(ChunkPos::new(10, 10)), FULL_CHUNK_LEVEL);
        assert!(t.is_entity_ticking(ChunkPos::new(2, 2)));
        assert!(!t.is_entity_ticking(ChunkPos::new(10, 10)));

        // Move player to (10, 10): cached miss at (10, 10) must become 29 and old (2, 2) must become 33.
        let (f, p, d) = empty_sets();
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let unload_delay = UnloadDelayTickets::default();
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        t.refresh(&src, [ChunkPos::new(10, 10), ChunkPos::new(10, 10)].into_iter(), 2);
        assert_eq!(t.level(ChunkPos::new(10, 10)), 29);
        assert!(t.is_entity_ticking(ChunkPos::new(10, 10)));
        assert_eq!(t.level(ChunkPos::new(2, 2)), FULL_CHUNK_LEVEL);
        assert!(!t.is_entity_ticking(ChunkPos::new(2, 2)));

        let single = levels_for(&[ChunkPos::new(10, 10)], 2);
        assert_eq!(t.entity_ticking(), single.entity_ticking());
        assert_eq!(t.block_ticking(), single.block_ticking());

        // Verify TLS cache invalidation and concurrent Sync reads across threads.
        assert_eq!(t.level_via_tls(ChunkPos::new(10, 10)), 29);
        assert_eq!(t.level_via_tls(ChunkPos::new(2, 2)), FULL_CHUNK_LEVEL);
        std::thread::scope(|s| {
            for _ in 0..4 {
                let snap = &t;
                s.spawn(move || {
                    assert_eq!(snap.level(ChunkPos::new(10, 10)), 29);
                    assert_eq!(snap.level_via_tls(ChunkPos::new(10, 10)), 29);
                    assert_eq!(snap.level(ChunkPos::new(2, 2)), FULL_CHUNK_LEVEL);
                    assert_eq!(snap.level_via_tls(ChunkPos::new(2, 2)), FULL_CHUNK_LEVEL);
                });
            }
        });
    }

    #[test]
    fn unload_delay_ticket_keeps_entity_ticking_until_expiry() {
        let (f, p, d) = empty_sets();
        let (portal, pearl) = (TimedTickets::portal(), TimedTickets::ender_pearl());
        let mut unload_delay = UnloadDelayTickets::default();
        let center = ChunkPos::new(12, -8);
        let sim = 4;
        assert!(unload_delay.place(center, player_ticket_level(sim), 3));
        assert!(unload_delay.covers_entity_ticking(ChunkPos::new(16, -4)));
        assert!(!unload_delay.covers_entity_ticking(ChunkPos::new(17, -8)));

        let mut t = TicketLevels::default();
        for _ in 0..3 {
            unload_delay.purge();
            let src = TicketSources {
                forced: &f,
                plugin: &p,
                dragon: &d,
                dragon_center: None,
                portal: &portal,
                ender_pearl: &pearl,
                unload_delay: &unload_delay,
            };
            t.refresh(&src, std::iter::empty(), sim);
            assert!(t.is_entity_ticking(center), "must stay entity-ticking during grace");
            assert!(t.is_entity_ticking(ChunkPos::new(16, -4)));
        }
        // 4th purge drops the ticket (ticks_left: 0 -> -1).
        unload_delay.purge();
        assert!(unload_delay.is_empty());
        let src = TicketSources {
            forced: &f,
            plugin: &p,
            dragon: &d,
            dragon_center: None,
            portal: &portal,
            ender_pearl: &pearl,
            unload_delay: &unload_delay,
        };
        t.refresh(&src, std::iter::empty(), sim);
        assert!(!t.is_entity_ticking(center), "must drop entity-ticking after expiry");
    }
}
