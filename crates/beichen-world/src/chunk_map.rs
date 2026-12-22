//! Loaded-chunk table behind [`crate::state::World::chunks`], plus the
//! stack-local [`CachedWorld4x4`] reader for Stage 3 parallel workers.
//!
//! A hash index over a dense slot vector. The index is an `FxHashMap<ChunkPos,
//! u32>` with the same hasher, key set and insert/remove sequence as the
//! `FxHashMap<ChunkPos, V>` it replaces. hashbrown's layout depends on keys,
//! hashes and history, not on the value type, so every order-dependent loop
//! over the chunks (`iter`, `keys`, `values`) visits them in the same order.
//!
//! Why: a probe of the old table touched a bucket of `size_of::<V>()` bytes
//! (a `LoadedChunk` is ~616 B), so each lookup in a cold chunk paid for the
//! bucket's cache lines. The index buckets here are 12 bytes, and lookups stay
//! `Sync` with zero atomics on the read path:
//! - On non-MinGW targets, a per-thread 16×16 direct-mapped TLS cache tagged
//!   by `(map_id, generation)` gives both the tick thread and every Rayon
//!   worker L1-hot hit/miss locality without making `ChunkMap` `!Sync`.
//! - On `x86_64-pc-windows-gnu` (where `TlsGetValue` is expensive), `get`
//!   probes `index` directly and hot parallel loops wrap `&World` in the
//!   stack-local 16-entry [`CachedWorld4x4`].
//!
//! Slot order is not iteration order. Values stay in `slots`, `keys` mirrors
//! them for the swap-remove fix-up, and `generation` is bumped on new-key
//! `insert` (invalidating negative cache entries) and `remove` (invalidating
//! removed/swapped slots) across all threads in O(1).

use std::cell::Cell;
use std::ops::Index;
use std::sync::atomic::{AtomicU64, Ordering};

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos};
use mc_physics::{BlockGetter, BorderBox};
use rustc_hash::FxHashMap;

use crate::state::{LoadedChunk, World};

/// Negative-lookup cache sentinel: position is known absent for the current generation.
const MISS_SLOT: u32 = u32::MAX - 1;

/// Monotonic non-zero id generator for [`ChunkMap`] instances (`0` is reserved
/// for empty TLS cache entries).
static NEXT_MAP_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_map_id() -> u64 {
    loop {
        let id = NEXT_MAP_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[cfg(any(test, not(all(windows, target_env = "gnu"))))]
mod tls_cache {
    use std::cell::Cell;

    use mc_data::math::ChunkPos;

    pub(super) const CACHE_LEN: usize = 256;

    #[derive(Clone, Copy)]
    pub(super) struct Entry {
        pub map_id: u64,
        pub generation: u64,
        pub pos: ChunkPos,
        pub slot: u32,
    }

    impl Entry {
        pub const EMPTY: Self = Self {
            map_id: 0,
            generation: 0,
            pos: ChunkPos::new(0, 0),
            slot: u32::MAX,
        };
    }

    #[inline]
    pub(super) const fn cache_idx(pos: ChunkPos) -> usize {
        ((pos.x as usize) & 15) | (((pos.z as usize) & 15) << 4)
    }

    thread_local! {
        /// Per-thread 16×16 spatial direct-mapped cache (`(x & 15) | ((z & 15) << 4)`),
        /// tagged by `(map_id, generation)` so multiple worlds and concurrent
        /// reader threads share zero mutable state and pay zero atomics on reads.
        pub(super) static CHUNK_CACHE: [Cell<Entry>; CACHE_LEN] =
            const { [const { Cell::new(Entry::EMPTY) }; CACHE_LEN] };
    }
}

pub struct ChunkMap<V> {
    /// Position → slot. Structure-identical to the map this replaces.
    index: FxHashMap<ChunkPos, u32>,
    /// Values, dense. A slot changes only through `remove`'s swap.
    slots: Vec<V>,
    /// `keys[s]` is the position stored in slot `s`.
    keys: Vec<ChunkPos>,
    /// Unique non-zero map identifier for TLS cache tagging across worlds.
    #[cfg_attr(all(windows, target_env = "gnu"), allow(dead_code))]
    map_id: u64,
    /// Monotonic structural generation (never `0`). Bumped on new-key `insert`
    /// and `remove` so every thread's TLS cache invalidates in O(1) without
    /// cross-thread coordination. Zero cost on reads.
    generation: u64,
}

const _: () = {
    fn assert_sync<T: Sync>() {}
    fn assert_chunk_map_sync<V: Sync>() {
        assert_sync::<ChunkMap<V>>();
    }
    let _ = assert_chunk_map_sync::<u32>;
};

impl<V> Default for ChunkMap<V> {
    fn default() -> Self {
        Self {
            index: FxHashMap::default(),
            slots: Vec::new(),
            keys: Vec::new(),
            map_id: next_map_id(),
            generation: 1,
        }
    }
}

impl<V> ChunkMap<V> {
    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Structural generation counter, incremented on new-key `insert` and `remove`.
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

    /// Lookup `pos` through the per-thread 16×16 direct-mapped TLS cache.
    #[cfg(any(test, not(all(windows, target_env = "gnu"))))]
    #[inline]
    fn slot_via_tls(&self, pos: &ChunkPos) -> Option<usize> {
        let idx = tls_cache::cache_idx(*pos);
        tls_cache::CHUNK_CACHE.with(|cache| {
            let e = cache[idx].get();
            if e.map_id == self.map_id && e.generation == self.generation && e.pos == *pos {
                return if e.slot == MISS_SLOT { None } else { Some(e.slot as usize) };
            }
            match self.index.get(pos) {
                Some(&s) => {
                    cache[idx].set(tls_cache::Entry {
                        map_id: self.map_id,
                        generation: self.generation,
                        pos: *pos,
                        slot: s,
                    });
                    Some(s as usize)
                }
                None => {
                    cache[idx].set(tls_cache::Entry {
                        map_id: self.map_id,
                        generation: self.generation,
                        pos: *pos,
                        slot: MISS_SLOT,
                    });
                    None
                }
            }
        })
    }

    /// Slot of `pos`. Uses the 16×16 TLS cache on non-MinGW targets; probes
    /// `index` directly on `x86_64-pc-windows-gnu` to avoid `TlsGetValue` cost.
    #[inline]
    fn slot(&self, pos: &ChunkPos) -> Option<usize> {
        #[cfg(not(all(windows, target_env = "gnu")))]
        {
            self.slot_via_tls(pos)
        }
        #[cfg(all(windows, target_env = "gnu"))]
        {
            self.index.get(pos).map(|&s| s as usize)
        }
    }

    #[inline]
    pub fn get(&self, pos: &ChunkPos) -> Option<&V> {
        self.slot(pos).map(|s| &self.slots[s])
    }

    #[inline]
    pub fn get_mut(&mut self, pos: &ChunkPos) -> Option<&mut V> {
        let s = self.slot(pos)?;
        Some(&mut self.slots[s])
    }

    #[inline]
    pub fn contains_key(&self, pos: &ChunkPos) -> bool {
        self.slot(pos).is_some()
    }

    /// Replaces the value of an existing position in place, or appends a new
    /// slot. Returns the previous value, like `HashMap::insert`.
    ///
    /// The reserve comes first, as in `HashMap::insert`: hashbrown grows the
    /// table before probing, even when the key already exists, so this keeps
    /// the table (and with it the iteration order) on the same calls.
    pub fn insert(&mut self, pos: ChunkPos, value: V) -> Option<V> {
        self.index.reserve(1);
        if let Some(&s) = self.index.get(&pos) {
            // In-place replacement keeps the slot index stable: no TLS cache
            // entry across any thread is invalidated.
            return Some(std::mem::replace(&mut self.slots[s as usize], value));
        }
        let s = u32::try_from(self.slots.len()).expect("loaded chunk slots exceed u32");
        assert!(s < MISS_SLOT, "loaded chunk slots exceed cache sentinel");
        self.slots.push(value);
        self.keys.push(pos);
        self.index.insert(pos, s);
        // Invalidate any negative (`MISS_SLOT`) TLS entries cached by reader threads.
        self.bump_generation();
        None
    }

    pub fn remove(&mut self, pos: &ChunkPos) -> Option<V> {
        let s = self.index.remove(pos)? as usize;
        let value = self.slots.swap_remove(s);
        self.keys.swap_remove(s);
        if s < self.keys.len() {
            // The former last slot moved into `s`: renumber its index entry
            // (a value update, so the index layout is untouched).
            let moved = self.keys[s];
            *self.index.get_mut(&moved).expect("moved chunk stays indexed") = s as u32;
        }
        // Invalidate both removed and swap-moved slots across all threads' TLS caches.
        self.bump_generation();
        Some(value)
    }

    /// Keys in index (hash) order.
    pub fn keys(&self) -> impl Iterator<Item = &ChunkPos> {
        self.index.keys()
    }

    /// Values in index (hash) order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.index.values().map(move |&s| &self.slots[s as usize])
    }

    /// `(position, value)` pairs in index (hash) order.
    pub fn iter(&self) -> impl Iterator<Item = (&ChunkPos, &V)> {
        self.index.iter().map(move |(k, &s)| (k, &self.slots[s as usize]))
    }

    /// Mutable `(position, value)` pairs in index (hash) order. Each slot is
    /// handed out once; the slot references are collected first so the walk
    /// can follow the index order without aliasing.
    pub fn iter_mut<'a>(&'a mut self) -> impl Iterator<Item = (&'a ChunkPos, &'a mut V)> + 'a {
        let index = &self.index;
        let mut slots: Vec<Option<&'a mut V>> = self.slots.iter_mut().map(Some).collect();
        index.iter().map(move |(k, &s)| (k, slots[s as usize].take().expect("each chunk slot is visited once")))
    }

    /// Mutable values in index (hash) order.
    pub fn values_mut<'a>(&'a mut self) -> impl Iterator<Item = &'a mut V> + 'a {
        self.iter_mut().map(|(_, v)| v)
    }

    /// Mutable `(position, value)` pairs in dense slot order — zero heap
    /// allocation and sequential cache-friendly memory traversal. Use when the
    /// caller is order-independent (e.g. deterministic heap/age sweeps).
    #[inline]
    pub fn iter_mut_dense(&mut self) -> impl Iterator<Item = (&ChunkPos, &mut V)> {
        self.keys.iter().zip(self.slots.iter_mut())
    }

    /// Drain all `(position, value)` pairs in dense slot order while retaining
    /// backing capacities, bumping `generation` once.
    pub fn drain_dense(&mut self) -> impl Iterator<Item = (ChunkPos, V)> + '_ {
        self.index.clear();
        self.bump_generation();
        self.keys.drain(..).zip(self.slots.drain(..))
    }
}

impl<V> Index<&ChunkPos> for ChunkMap<V> {
    type Output = V;

    fn index(&self, pos: &ChunkPos) -> &V {
        self.get(pos).expect("no loaded chunk at this position")
    }
}

const CACHE4X4_LEN: usize = 16;

#[inline]
const fn cache4x4_idx(pos: ChunkPos) -> usize {
    ((pos.x as usize) & 3) | (((pos.z as usize) & 3) << 2)
}

/// Stack-local 4×4 (16-entry) direct-mapped chunk cache over `&'a World`.
///
/// Designed for tight read-only loops inside Stage 3 parallel workers (tile-
/// bucketed mobs, random ticks, natural spawning, collision sweeps):
/// - Eliminates `ChunkMap` hash probes across any 4×4-chunk macro-tile.
/// - Zero `TlsGetValue` calls on Windows GNU and zero atomics on any platform.
/// - Caches both hits (`Some(&LoadedChunk)`) and unloaded misses (`None`).
pub struct CachedWorld4x4<'a> {
    world: &'a World,
    slots: [Cell<Option<(ChunkPos, Option<&'a LoadedChunk>)>>; CACHE4X4_LEN],
}

impl<'a> CachedWorld4x4<'a> {
    #[inline]
    pub fn new(world: &'a World) -> Self {
        Self {
            world,
            slots: [const { Cell::new(None) }; CACHE4X4_LEN],
        }
    }

    /// Underlying read-only world reference.
    #[inline]
    pub fn world(&self) -> &'a World {
        self.world
    }

    /// Clear all 16 cached chunk slots.
    #[inline]
    pub fn clear(&self) {
        for slot in &self.slots {
            slot.set(None);
        }
    }

    /// Cached chunk lookup (`(cx & 3) | ((cz & 3) << 2)` direct-mapped).
    #[inline]
    pub fn chunk(&self, cp: ChunkPos) -> Option<&'a LoadedChunk> {
        let idx = cache4x4_idx(cp);
        if let Some((cached_cp, lc)) = self.slots[idx].get()
            && cached_cp == cp
        {
            return lc;
        }
        let lc = self.world.chunk(cp);
        self.slots[idx].set(Some((cp, lc)));
        lc
    }

    /// Hot-tier-only block read: `Some` when `pos` is inside build height
    /// and its chunk is resident in the hot map, otherwise `None`
    /// (outside build height, unloaded, or frozen in the cold tier).
    /// Allocation-free; callers needing frozen chunks resolve `None`
    /// through `World::block_state` themselves.
    #[inline]
    pub fn hot_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        if !self.world.range.contains_y(pos.y) {
            return None;
        }
        self.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))
            .map(|lc| lc.chunk.get_block(pos))
    }

    /// Cached `Level.getBlockState` (`AIR` outside build height or unloaded chunks).
    #[inline]
    pub fn block_state(&self, pos: BlockPos) -> BlockState {
        self.hot_block_state(pos).unwrap_or(BlockState::AIR)
    }
}

impl<'a> BlockGetter for CachedWorld4x4<'a> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        CachedWorld4x4::block_state(self, pos)
    }

    #[inline]
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<Aabb>> {
        self.world.moving_piston(pos).map(|m| m.collision_shape())
    }

    #[inline]
    fn has_moving_pistons(&self) -> bool {
        !self.world.moving_pistons.is_empty()
    }

    #[inline]
    fn collision_border(&self) -> Option<BorderBox> {
        self.world.collision_border
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::piston_moving::MovingPiston;
    use crate::state::ChunkStatus;
    use mc_data::block::Block;
    use mc_physics::Face;
    use mc_world::Chunk;
    use mc_world::chunk::HeightRange;

    /// Deterministic xorshift, so failures replay exactly.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn assert_same(map: &ChunkMap<u32>, model: &FxHashMap<ChunkPos, u32>) {
        assert_eq!(map.len(), model.len());
        assert_eq!(map.is_empty(), model.is_empty());
        // Iteration order must match the plain FxHashMap built from the same
        // operation sequence: that equality is what keeps chunk loops exact.
        let got: Vec<(ChunkPos, u32)> = map.iter().map(|(k, v)| (*k, *v)).collect();
        let want: Vec<(ChunkPos, u32)> = model.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(got, want, "iteration order / contents diverged");
        let got_keys: Vec<ChunkPos> = map.keys().copied().collect();
        let want_keys: Vec<ChunkPos> = model.keys().copied().collect();
        assert_eq!(got_keys, want_keys);
        let got_vals: Vec<u32> = map.values().copied().collect();
        let want_vals: Vec<u32> = model.values().copied().collect();
        assert_eq!(got_vals, want_vals);
    }

    /// Random insert / remove / get / get_mut / iter_mut walk over a small
    /// key space (many removes and swaps) and a wider one (rehash growth),
    /// checked against the plain map after every operation.
    #[test]
    fn matches_plain_fxhashmap_model() {
        for (seed, span) in [(1u64, 6i32), (7, 6), (42, 24), (99, 60), (1234, 3)] {
            let mut rng = Rng(seed);
            let mut map: ChunkMap<u32> = ChunkMap::default();
            let mut model: FxHashMap<ChunkPos, u32> = FxHashMap::default();
            for step in 0..20_000u32 {
                let pos = ChunkPos::new(
                    rng.below(2 * span as u64) as i32 - span,
                    rng.below(2 * span as u64) as i32 - span,
                );
                match rng.below(10) {
                    0..=3 => {
                        let v = rng.next() as u32;
                        assert_eq!(map.insert(pos, v), model.insert(pos, v), "insert step {step}");
                    }
                    4..=5 => {
                        assert_eq!(map.remove(&pos), model.remove(&pos), "remove step {step}");
                    }
                    6 => {
                        assert_eq!(map.get(&pos), model.get(&pos), "get step {step}");
                        assert_eq!(map.contains_key(&pos), model.contains_key(&pos));
                        if map.contains_key(&pos) {
                            assert_eq!(map[&pos], model[&pos]);
                        }
                    }
                    7 => {
                        let d = rng.next() as u32;
                        match (map.get_mut(&pos), model.get_mut(&pos)) {
                            (Some(a), Some(b)) => {
                                *a = a.wrapping_add(d);
                                *b = b.wrapping_add(d);
                            }
                            (None, None) => {}
                            _ => panic!("get_mut presence diverged at step {step}"),
                        }
                    }
                    8 => {
                        let d = rng.next() as u32;
                        for (_, v) in map.iter_mut() {
                            *v = v.wrapping_add(d);
                        }
                        for v in model.values_mut() {
                            *v = v.wrapping_add(d);
                        }
                    }
                    _ => {
                        for v in map.values_mut() {
                            *v ^= 0x5a5a;
                        }
                        for v in model.values_mut() {
                            *v ^= 0x5a5a;
                        }
                    }
                }
                assert_same(&map, &model);
            }
        }
    }

    /// The cache must not survive a remove that moves another slot.
    #[test]
    fn cache_survives_no_swap_and_follows_swap_remove() {
        let mut map: ChunkMap<u32> = ChunkMap::default();
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(1, 0);
        let c = ChunkPos::new(2, 0);
        map.insert(a, 10);
        map.insert(b, 20);
        map.insert(c, 30);
        // Cache `c` (last slot), then remove `a`: `c` moves into a's slot.
        assert_eq!(map.get(&c), Some(&30));
        assert_eq!(map.slot_via_tls(&c).map(|s| map.slots[s]), Some(30));
        let gen_before_remove = map.generation();
        assert_eq!(map.remove(&a), Some(10));
        assert_ne!(map.generation(), gen_before_remove, "remove must bump generation");
        assert_eq!(map.get(&c), Some(&30));
        assert_eq!(map.slot_via_tls(&c).map(|s| map.slots[s]), Some(30));
        assert_eq!(map.get(&b), Some(&20));
        assert_eq!(map.get(&a), None);
        assert_eq!(map.slot_via_tls(&a), None);
        // Replacing a value keeps its slot and generation; the cached read sees the new value.
        let gen_before_replace = map.generation();
        assert_eq!(map.insert(c, 33), Some(30));
        assert_eq!(map.generation(), gen_before_replace, "in-place replace keeps generation");
        assert_eq!(map.get(&c), Some(&33));
        assert_eq!(map.slot_via_tls(&c).map(|s| map.slots[s]), Some(33));
        *map.get_mut(&b).unwrap() += 1;
        assert_eq!(map.get(&b), Some(&21));
        assert!(!map.contains_key(&a));
        assert_eq!(map.len(), 2);
    }

    /// A cached miss for an unloaded position must be invalidated when that position is later inserted.
    #[test]
    fn negative_cache_is_invalidated_on_insert_and_4x4_window_has_no_alias() {
        let mut map: ChunkMap<i32> = ChunkMap::default();
        let origin = ChunkPos::new(0, 0);
        assert_eq!(map.get(&origin), None);
        assert_eq!(map.slot_via_tls(&origin), None);
        assert!(!map.contains_key(&origin));
        assert_eq!(map.insert(origin, 42), None);
        assert_eq!(map.get(&origin), Some(&42));
        assert_eq!(map.slot_via_tls(&origin).map(|s| map.slots[s]), Some(42));
        for dx in -1..=2 {
            for dz in -1..=2 {
                let p = ChunkPos::new(dx, dz);
                if p != origin {
                    assert_eq!(map.get(&p), None);
                    assert_eq!(map.slot_via_tls(&p), None);
                    assert_eq!(map.insert(p, dx * 10 + dz), None);
                }
            }
        }
        for dx in -1..=2 {
            for dz in -1..=2 {
                let p = ChunkPos::new(dx, dz);
                let expected = if p == origin { 42 } else { dx * 10 + dz };
                assert_eq!(map.get(&p), Some(&expected));
                assert_eq!(map.slot_via_tls(&p).map(|s| map.slots[s]), Some(expected));
            }
        }
    }

    /// Concurrent readers across threads (`ChunkMap: Sync`) plus cross-generation
    /// invalidation and multi-map TLS isolation.
    #[test]
    fn concurrent_reads_generation_invalidation_and_map_id_isolation() {
        let mut map_a: ChunkMap<i32> = ChunkMap::default();
        let mut map_b: ChunkMap<i32> = ChunkMap::default();
        for x in 0..8 {
            for z in 0..8 {
                let cp = ChunkPos::new(x, z);
                map_a.insert(cp, x * 100 + z);
                map_b.insert(cp, -(x * 100 + z) - 1);
            }
        }

        // Phase 1: concurrent readers on both maps (hits + negative misses).
        std::thread::scope(|s| {
            for _ in 0..4 {
                let a = &map_a;
                let b = &map_b;
                s.spawn(move || {
                    for _ in 0..3 {
                        for x in 0..10 {
                            for z in 0..10 {
                                let cp = ChunkPos::new(x, z);
                                let want_a = (x < 8 && z < 8).then_some(x * 100 + z);
                                let want_b = (x < 8 && z < 8).then_some(-(x * 100 + z) - 1);
                                assert_eq!(a.get(&cp).copied(), want_a);
                                assert_eq!(a.slot_via_tls(&cp).map(|i| a.slots[i]), want_a);
                                assert_eq!(b.get(&cp).copied(), want_b);
                                assert_eq!(b.slot_via_tls(&cp).map(|i| b.slots[i]), want_b);
                            }
                        }
                    }
                });
            }
        });

        // Also prime the main thread's TLS cache with both hits and misses before mutating.
        assert_eq!(map_a.slot_via_tls(&ChunkPos::new(0, 0)).map(|i| map_a.slots[i]), Some(0));
        assert_eq!(map_a.slot_via_tls(&ChunkPos::new(9, 9)), None);

        // Phase 2: mutate `map_a` (remove triggers swap-remove; insert populates prior miss).
        assert_eq!(map_a.remove(&ChunkPos::new(0, 0)), Some(0));
        assert_eq!(map_a.remove(&ChunkPos::new(3, 4)), Some(304));
        assert_eq!(map_a.insert(ChunkPos::new(9, 9), 909), None);

        // Main thread immediately observes post-mutation state through TLS cache.
        assert_eq!(map_a.slot_via_tls(&ChunkPos::new(0, 0)), None);
        assert_eq!(map_a.slot_via_tls(&ChunkPos::new(3, 4)), None);
        assert_eq!(map_a.slot_via_tls(&ChunkPos::new(9, 9)).map(|i| map_a.slots[i]), Some(909));

        // Phase 3: concurrent readers verify every surviving/moved/removed/new chunk.
        std::thread::scope(|s| {
            for _ in 0..4 {
                let a = &map_a;
                s.spawn(move || {
                    for x in 0..10 {
                        for z in 0..10 {
                            let cp = ChunkPos::new(x, z);
                            let want = if cp == ChunkPos::new(9, 9) {
                                Some(909)
                            } else if cp == ChunkPos::new(0, 0) || cp == ChunkPos::new(3, 4) {
                                None
                            } else if x < 8 && z < 8 {
                                Some(x * 100 + z)
                            } else {
                                None
                            };
                            assert_eq!(a.get(&cp).copied(), want);
                            assert_eq!(a.slot_via_tls(&cp).map(|i| a.slots[i]), want);
                        }
                    }
                });
            }
        });
    }

    /// `CachedWorld4x4` matches `World` across a 4×4 window, unloaded misses,
    /// cache-slot eviction (`(4, 0)` colliding with `(0, 0)`), out-of-height
    /// reads, moving pistons, collision borders, and concurrent worker threads.
    #[test]
    fn cached_world_4x4_hit_miss_eviction_and_block_getter_parity() {
        let dir = std::env::temp_dir().join(format!(
            "beichen_cached_world4x4_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut world =
            World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();

        let palette = [
            Block::from_name("minecraft:stone").unwrap().default_state(),
            Block::from_name("minecraft:granite").unwrap().default_state(),
            Block::from_name("minecraft:diorite").unwrap().default_state(),
            Block::from_name("minecraft:andesite").unwrap().default_state(),
            Block::from_name("minecraft:oak_planks").unwrap().default_state(),
        ];

        // Load a 5×4 strip (missing (2, 2) on purpose to exercise cached negative misses).
        for cx in 0..5 {
            for cz in 0..4 {
                if cx == 2 && cz == 2 {
                    continue;
                }
                let cp = ChunkPos::new(cx, cz);
                let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
                let state = palette[((cx * 4 + cz) as usize) % palette.len()];
                chunk
                    .set_block(BlockPos::new(cx * 16 + 3, 64, cz * 16 + 7), state)
                    .unwrap();
                world.chunks.insert(
                    cp,
                    LoadedChunk {
                        chunk,
                        unviewed_ticks: 0,
                        status: ChunkStatus::Full,
                        in_halo: false,
                    },
                );
            }
        }

        let border = BorderBox {
            min_x: -100.0,
            max_x: 100.0,
            min_z: -100.0,
            max_z: 100.0,
        };
        world.collision_border = Some(border);
        let piston_pos = BlockPos::new(5, 65, 5);
        world.set_moving_piston(
            piston_pos,
            MovingPiston::new(palette[0], Face::East.ordinal(), true, false),
        );

        // Prove `&World` is `Sync` and multiple workers can hold independent `CachedWorld4x4`s.
        std::thread::scope(|s| {
            for _ in 0..4 {
                let w = &world;
                s.spawn(move || {
                    let cached = CachedWorld4x4::new(w);
                    assert_eq!(BlockGetter::collision_border(&cached), Some(border));
                    assert_eq!(
                        BlockGetter::moving_piston_shapes(&cached, piston_pos),
                        w.moving_piston(piston_pos).map(|m| m.collision_shape())
                    );
                    assert_eq!(
                        BlockGetter::moving_piston_shapes(&cached, BlockPos::new(6, 65, 5)),
                        None
                    );

                    // Out-of-height bounds read returns AIR.
                    assert_eq!(cached.block_state(BlockPos::new(3, -100, 7)), BlockState::AIR);
                    assert_eq!(cached.block_state(BlockPos::new(3, 400, 7)), BlockState::AIR);

                    // 4×4 window: prime cache, then re-read on guaranteed cache hits.
                    for pass in 0..2 {
                        for cx in 0..4 {
                            for cz in 0..4 {
                                let pos = BlockPos::new(cx * 16 + 3, 64, cz * 16 + 7);
                                let got = BlockGetter::block_state(&cached, pos);
                                let want = w.block_state(pos);
                                assert_eq!(got, want, "pass {pass} mismatch at {pos:?}");
                            }
                        }
                    }

                    // Slot collision/eviction: (4, 0) aliases (0, 0) in 4×4 index.
                    let p0 = BlockPos::new(3, 64, 7);
                    let p4 = BlockPos::new(4 * 16 + 3, 64, 7);
                    assert_eq!(cached.block_state(p4), w.block_state(p4));
                    assert_eq!(cached.block_state(p0), w.block_state(p0));

                    // Unloaded chunk miss + clear() roundtrip.
                    let miss_pos = BlockPos::new(2 * 16 + 3, 64, 2 * 16 + 7);
                    assert!(cached.chunk(ChunkPos::new(2, 2)).is_none());
                    assert_eq!(cached.block_state(miss_pos), BlockState::AIR);
                    cached.clear();
                    assert_eq!(cached.block_state(p0), w.block_state(p0));
                });
            }
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
