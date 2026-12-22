//! `it.unimi.dsi.fastutil.longs.Long2ObjectOpenHashMap` (fastutil 8.5.18), reproduced exactly.
//!
//! Vanilla's `Blender` keeps its per-chunk `BlendingData` in these maps and sums over them with
//! `forEach` (`Blender`). The sums are floating point, so the visiting
//! order decides the last bits of the blended values. The order is therefore part of the contract:
//! the hash (`HashCommon.mix`), the linear probing, the growth rule (`size > maxFill`, rehash to
//! `arraySize(size + 1, 0.75)`) and the reverse walk of `forEach` are all reproduced here. The key
//! `0` lives in its own slot (`containsNullKey`), which `forEach` visits first.
//!
//! The order is checked against the real jar: `tests/fixtures/fastutil-long-order.txt` is produced by
//! `tools/worldgen-probe/blending/fastutil/gen_fixture.py` and the test replays every case.

/// `HashCommon.mix(long)` (fastutil 8.5.18): the multiplier is `0x9E3779B97F4A7C15` (`-7046029254386353131`).
fn mix(key: i64) -> u64 {
    let mut h = (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 32;
    h ^= h >> 16;
    h
}

/// `HashCommon.nextPowerOfTwo` for a positive count.
fn next_power_of_two(x: u64) -> u64 {
    if x <= 1 {
        1
    } else {
        1u64 << (64 - (x - 1).leading_zeros())
    }
}

/// `HashCommon.arraySize(expected, f)` = `max(2, nextPowerOfTwo(ceil(expected / f)))`.
fn array_size(expected: usize, f: f32) -> usize {
    let needed = (expected as f64 / f64::from(f)).ceil() as u64;
    next_power_of_two(needed).max(2) as usize
}

/// `HashCommon.maxFill(n, f)` = `min(ceil(n * f), n - 1)`.
fn max_fill(n: usize, f: f32) -> usize {
    ((n as f64 * f64::from(f)).ceil() as usize).min(n - 1)
}

/// A `Long2ObjectOpenHashMap<V>` with fastutil's layout and iteration order.
#[derive(Clone, Debug)]
pub struct LongObjectMap<V> {
    /// Table size (a power of two); `key`/`val` have one extra slot for the key `0`.
    n: usize,
    mask: usize,
    max_fill: usize,
    load_factor: f32,
    key: Vec<i64>,
    val: Vec<Option<V>>,
    size: usize,
    contains_null: bool,
}

impl<V> Default for LongObjectMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> LongObjectMap<V> {
    /// `new Long2ObjectOpenHashMap()`: expected 16 at load factor 0.75.
    pub fn new() -> Self {
        let f = 0.75f32;
        let n = array_size(16, f);
        Self {
            n,
            mask: n - 1,
            max_fill: max_fill(n, f),
            load_factor: f,
            key: vec![0; n + 1],
            val: (0..=n).map(|_| None).collect(),
            size: 0,
            contains_null: false,
        }
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.size
    }

    /// Whether the map has no entries.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// `find`: the slot holding `key`, or `-(insertion slot) - 1` when absent.
    fn find(&self, key: i64) -> isize {
        if key == 0 {
            return if self.contains_null { self.n as isize } else { -(self.n as isize) - 1 };
        }
        let mut pos = (mix(key) as usize) & self.mask;
        while self.key[pos] != 0 {
            if self.key[pos] == key {
                return pos as isize;
            }
            pos = (pos + 1) & self.mask;
        }
        -(pos as isize) - 1
    }

    /// `Long2ObjectOpenHashMap.put`: replaces the value of an existing key, else inserts.
    pub fn put(&mut self, key: i64, value: V) {
        let pos = self.find(key);
        if pos >= 0 {
            self.val[pos as usize] = Some(value);
            return;
        }
        self.insert((-pos - 1) as usize, key, value);
    }

    /// `Long2ObjectOpenHashMap.get`.
    pub fn get(&self, key: i64) -> Option<&V> {
        let pos = self.find(key);
        if pos >= 0 {
            self.val[pos as usize].as_ref()
        } else {
            None
        }
    }

    fn insert(&mut self, pos: usize, key: i64, value: V) {
        if pos == self.n {
            self.contains_null = true;
        } else {
            self.key[pos] = key;
        }
        self.val[pos] = Some(value);
        self.size += 1;
        if self.size > self.max_fill {
            self.rehash(array_size(self.size + 1, self.load_factor));
        }
    }

    /// `rehash(newN)`: re-inserts the keys walking the old table from the top down.
    fn rehash(&mut self, new_n: usize) {
        let new_mask = new_n - 1;
        let mut new_key = vec![0i64; new_n + 1];
        let mut new_val: Vec<Option<V>> = (0..=new_n).map(|_| None).collect();
        let old_n = self.n;
        let mut i = old_n;
        let mut remaining = self.size - usize::from(self.contains_null);
        while remaining != 0 {
            remaining -= 1;
            i -= 1;
            while self.key[i] == 0 {
                i -= 1;
            }
            let k = self.key[i];
            let mut pos = (mix(k) as usize) & new_mask;
            while new_key[pos] != 0 {
                pos = (pos + 1) & new_mask;
            }
            new_key[pos] = k;
            new_val[pos] = self.val[i].take();
        }
        new_val[new_n] = self.val[old_n].take();
        self.n = new_n;
        self.mask = new_mask;
        self.max_fill = max_fill(new_n, self.load_factor);
        self.key = new_key;
        self.val = new_val;
    }

    /// `forEach(LongObjectBiConsumer)`: the key `0` first when present, then the table from the
    /// highest slot down to slot 0, skipping empty slots.
    pub fn for_each(&self, mut visit: impl FnMut(i64, &V)) {
        if self.contains_null {
            if let Some(v) = self.val[self.n].as_ref() {
                visit(0, v);
            }
        }
        let mut i = self.n;
        while i != 0 {
            i -= 1;
            if self.key[i] != 0 {
                if let Some(v) = self.val[i].as_ref() {
                    visit(self.key[i], v);
                }
            }
        }
    }
}

/// The iteration order of a fastutil `LongOpenHashSet` (8.5.18) after `add` of `keys` in order.
///
/// The set has the same table as the map (`add` inserts at the first free slot of `mix(key) & mask`, grows when the
/// new size exceeds `maxFill` to `arraySize(size + 1, f)`, and rehashes top-down), and its `iterator()` visits the
/// key `0` first and then the slots from the top down, as `forEach` does. Verified against the real jar:
/// `tests/fixtures/fastutil-long-set-order.txt` is produced by `tools/worldgen-probe/blending/fastutil/gen_fixture_set.py`
/// and `tests/long_object_map.rs` replays every case. `StructureManager.fillStartsForStructure` walks reference sets in
/// this order (`StructureManager`), and `ChunkSerializer` writes them in it.
pub fn long_open_hash_set_order(keys: &[i64]) -> Vec<i64> {
    let mut set: LongObjectMap<()> = LongObjectMap::new();
    for &key in keys {
        // A duplicate `add` leaves the table unchanged, as `put` does for an existing key.
        set.put(key, ());
    }
    let mut out = Vec::with_capacity(set.len());
    set.for_each(|key, _| out.push(key));
    out
}
