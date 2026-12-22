//! Bounded shared 2D page cache for `chunk_surface_level` preliminary values.
//!
//! Each lazily allocated page holds a 32×32 quart-column grid (128×128 blocks)
//! of [`OnceLock<AtomicI32>`] cells. A packed column key
//! (`column_as_long(qx, qz)`) maps bijectively to `(page_id, index)` by
//! stripping only the ten index bits, so unaligned/arbitrary public keys never
//! alias. Pages live in 64 deterministic shards, at most 4 pages per shard
//! (256 pages × 1,024 slots = 262,144 slots total).

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use rustc_hash::FxHashMap;

/// 64 shards × 4 pages/shard × 1024 slots/page = 262,144 slots total.
const PRELIM_SHARDS: usize = 64;
const PAGES_PER_SHARD: usize = 4;
const PAGE_SIDE: usize = 32;
const PAGE_SLOTS: usize = PAGE_SIDE * PAGE_SIDE;
/// Bits `2..=6` of `qx` (low dword) and `qz` (high dword) index a page cell.
const PAGE_INDEX_MASK: i64 = (31_i64 << 2) | (31_i64 << 34);

/// Splits a packed column key into its spatial page id and 32×32 cell index.
///
/// The ten index bits are stripped from `page_id` (only those bits, leaving
/// every other bit of an arbitrary `i64` intact), making `key -> (page_id,
/// index)` a bijection. Real quart columns (`qx`, `qz` multiples of 4) share a
/// page over 128×128 block columns; unaligned public keys remain exact.
#[inline(always)]
fn prelim_page_parts(key: i64) -> (i64, usize) {
    let index = (((key >> 2) & 31) + 32 * ((key >> 34) & 31)) as usize;
    (key & !PAGE_INDEX_MASK, index)
}

/// One 32×32 page of lazily initialized columns. A cell's `OnceLock` publishes
/// the first value (including `i32::MIN`/`MAX`/0) and makes concurrent first
/// computations single-flight; `insert` overwrites via the inner atomic.
#[derive(Debug)]
struct PrelimPage {
    cells: Box<[OnceLock<AtomicI32>]>,
    populated: AtomicU32,
}

impl PrelimPage {
    fn new() -> Self {
        let cells: Vec<OnceLock<AtomicI32>> = (0..PAGE_SLOTS).map(|_| OnceLock::new()).collect();
        Self {
            cells: cells.into_boxed_slice(),
            populated: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    fn get(&self, index: usize) -> Option<i32> {
        self.cells[index]
            .get()
            .map(|cell| cell.load(Ordering::Relaxed))
    }

    /// Runs `compute` at most once per cell. Other threads racing the same
    /// column block on the cell's `OnceLock`, then read the published value.
    #[inline]
    fn get_or_init(&self, index: usize, compute: impl FnOnce() -> i32) -> i32 {
        let cell = self.cells[index].get_or_init(|| {
            // Count evaluations, not contenders waiting on the same column.
            if crate::chunkgen::cache::timing_enabled() {
                crate::chunkgen::cache::record_prelim(false, 0);
            }
            let value = compute();
            self.populated.fetch_add(1, Ordering::Relaxed);
            AtomicI32::new(value)
        });
        cell.load(Ordering::Relaxed)
    }

    /// Stores `value`, overwriting any existing value, and counts the column
    /// only when this is the cell's first initialization.
    #[inline]
    fn insert(&self, index: usize, value: i32) {
        let cell = self.cells[index].get_or_init(|| {
            self.populated.fetch_add(1, Ordering::Relaxed);
            AtomicI32::new(value)
        });
        cell.store(value, Ordering::Relaxed);
    }

    #[inline]
    fn populated(&self) -> usize {
        self.populated.load(Ordering::Relaxed) as usize
    }
}

/// 64-shard preliminary-surface-level cache shared across worker threads (`EG1` + `FG3`).
/// Pages are resolved under a shard lock only once per locally pinned page;
/// individual columns are lock-free `OnceLock`/atomic cells.
#[derive(Debug)]
pub struct PrelimCache {
    shards: Box<[parking_lot::Mutex<FxHashMap<i64, Arc<PrelimPage>>>; PRELIM_SHARDS]>,
    id: u64,
    epoch: AtomicU64,
}

impl PrelimCache {
    pub fn new() -> Self {
        let v: Vec<parking_lot::Mutex<FxHashMap<i64, Arc<PrelimPage>>>> = (0..PRELIM_SHARDS)
            .map(|_| parking_lot::Mutex::new(FxHashMap::default()))
            .collect();
        Self {
            shards: v.into_boxed_slice().try_into().ok().expect("64 shards"),
            id: super::next_shared_cache_id(),
            epoch: AtomicU64::new(0),
        }
    }

    /// Unique, never-reused identity of this cache instance (see
    /// [`next_shared_cache_id`](super::next_shared_cache_id)).
    pub fn cache_id(&self) -> u64 {
        self.id
    }

    /// Invalidation epoch: bumped by [`Self::clear_and_shrink`] before any
    /// shard is emptied, so any front entry tagged with an older epoch is
    /// stale. (Prelim values are pure in seed+column, so a stale entry
    /// would still be *correct* — the epoch exists so fronts can be
    /// dropped wholesale together with the shared cache.)
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// Total populated columns across all shards (not pages). Locks each
    /// shard briefly and sums per-page counts; for reports and maintenance
    /// only, never the hot path.
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| {
                let pages = shard.lock();
                pages.values().map(|page| page.populated()).sum::<usize>()
            })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Empties every shard and returns its bucket capacity to the allocator
    /// (`shrink_to_fit`), after bumping the epoch. Returns the number of
    /// populated columns dropped. Values are recomputed identically on the
    /// next miss.
    pub fn clear_and_shrink(&self) -> usize {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let mut dropped = 0usize;
        for shard in self.shards.iter() {
            let mut pages = shard.lock();
            dropped += pages.values().map(|page| page.populated()).sum::<usize>();
            pages.clear();
            pages.shrink_to_fit();
        }
        dropped
    }

    #[inline(always)]
    fn shard_idx(page_id: i64) -> usize {
        // A column is packed as x | z << 32. The first varying Z bit of a
        // page is bit 39: hashing just the lower word thrashes every Z row.
        // Interleave neither axis with the cell bits: each 8×8 page square
        // uses every shard once, including across zero.
        (((page_id >> 7) & 7) | (((page_id >> 39) & 7) << 3)) as usize
    }

    fn page_locked(pages: &mut FxHashMap<i64, Arc<PrelimPage>>, page_id: i64) -> &Arc<PrelimPage> {
        if pages.len() == PAGES_PER_SHARD && !pages.contains_key(&page_id) {
            // Recycle only the outgoing row/column of a sliding 16×16
            // page window. Arbitrary unaligned public keys may occupy a
            // different combination of lanes, but never alias by lane.
            const LANE: i64 = (1 << 10) | (1 << 42);
            let victim = pages
                .keys()
                .copied()
                .find(|&old| (old ^ page_id) & LANE == 0)
                .unwrap_or_else(|| *pages.keys().next().unwrap());
            pages.remove(&victim);
        }
        pages
            .entry(page_id)
            .or_insert_with(|| Arc::new(PrelimPage::new()))
    }

    /// Resolves a page for local pinning. Called only on a local-front page
    /// miss; timing-enabled calls record the page resolution and the shard
    /// lock duration through `record_prelim_page`.
    fn pin_page(&self, page_id: i64) -> Arc<PrelimPage> {
        let shard = &self.shards[Self::shard_idx(page_id)];
        if !crate::chunkgen::cache::timing_enabled() {
            let mut pages = shard.lock();
            return Arc::clone(Self::page_locked(&mut pages, page_id));
        }
        let t0 = Instant::now();
        let page = {
            let mut pages = shard.lock();
            Arc::clone(Self::page_locked(&mut pages, page_id))
        };
        crate::chunkgen::cache::record_prelim_page(t0.elapsed().as_nanos() as u64);
        page
    }

    #[inline]
    pub fn get(&self, _qx: i32, _qz: i32, key: i64) -> Option<i32> {
        let (page_id, index) = prelim_page_parts(key);
        let shard = &self.shards[Self::shard_idx(page_id)];
        if !crate::chunkgen::cache::timing_enabled() {
            let pages = shard.lock();
            return pages.get(&page_id).and_then(|page| page.get(index));
        }
        let t0 = Instant::now();
        let hit = {
            let pages = shard.lock();
            pages.get(&page_id).and_then(|page| page.get(index))
        };
        crate::chunkgen::cache::record_prelim(hit.is_some(), t0.elapsed().as_nanos() as u64);
        hit
    }

    #[inline]
    pub fn insert(&self, _qx: i32, _qz: i32, key: i64, val: i32) {
        let (page_id, index) = prelim_page_parts(key);
        let shard = &self.shards[Self::shard_idx(page_id)];
        Self::page_locked(&mut shard.lock(), page_id).insert(index, val);
    }
}

impl Default for PrelimCache {
    fn default() -> Self {
        Self::new()
    }
}

/// One locally pinned page in a [`PrelimLocalPages`] 4×4 spatial front.
struct PrelimPagePin {
    page_id: i64,
    page: Arc<PrelimPage>,
}

/// Chunk-local 4×4 front of [`PrelimCache`] spatial pages pinned by
/// `NoiseInterp` (`H1`). Real quart columns map to 128×128-block pages, so a
/// 4×4 page front covers a 512×512-block (32×32 chunk) tile and resolves only
/// those pages from the shared shards. A pinned page is read without cloning
/// its `Arc`; the direct-map slot is only a placement hint and always checks
/// the full page id plus the cache id/epoch tag, so collisions and clears can
/// never alias.
pub(crate) struct PrelimLocalPages {
    tag: Option<(u64, u64)>,
    slots: [Option<PrelimPagePin>; 16],
}

impl PrelimLocalPages {
    pub(crate) fn new() -> Self {
        Self {
            tag: None,
            slots: std::array::from_fn(|_| None),
        }
    }

    #[inline(always)]
    fn slot_index(page_id: i64) -> usize {
        let x = ((page_id >> 7) & 3) as usize;
        let z = ((page_id >> 39) & 3) as usize;
        x | (z << 2)
    }

    /// Looks up the column, pinning its shared page on a local page miss and
    /// running `compute` at most once per column through the page cell's
    /// `OnceLock`. Hot samples touch only the local pin and its atomic cell.
    #[inline]
    pub(crate) fn get_or_init(
        &mut self,
        shared: &PrelimCache,
        key: i64,
        compute: impl FnOnce() -> i32,
    ) -> i32 {
        let tag = Some((shared.cache_id(), shared.epoch()));
        if self.tag != tag {
            self.tag = tag;
            for slot in &mut self.slots {
                *slot = None;
            }
        }
        let (page_id, index) = prelim_page_parts(key);
        let slot = Self::slot_index(page_id);
        if let Some(pin) = self.slots[slot].as_ref() {
            if pin.page_id == page_id {
                if let Some(value) = pin.page.get(index) {
                    return value;
                }
                return pin.page.get_or_init(index, compute);
            }
        }
        // A page miss is the only shared lock on this path. Its time is
        // already recorded by pin_page, independently of column reuse.
        let page = shared.pin_page(page_id);
        let value = match page.get(index) {
            Some(value) => {
                if crate::chunkgen::cache::timing_enabled() {
                    crate::chunkgen::cache::record_prelim(true, 0);
                }
                value
            }
            None => page.get_or_init(index, compute),
        };
        self.slots[slot] = Some(PrelimPagePin { page_id, page });
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Barrier, Condvar, Mutex};
    use std::time::Duration;

    fn packed(qx: i32, qz: i32) -> i64 {
        (qx as u32 as i64) | ((qz as u32 as i64) << 32)
    }

    #[test]
    fn page_parts_cover_negative_pages_and_unaligned_keys_bijectively() {
        for &base_x in &[-256, -128, 0, 128] {
            for &base_z in &[-256, -128, 0, 128] {
                let mut seen = std::collections::HashSet::new();
                for i in 0..32 {
                    for j in 0..32 {
                        let qx = base_x + 4 * i;
                        let qz = base_z + 4 * j;
                        let key = packed(qx, qz);
                        let (page_id, index) = prelim_page_parts(key);
                        assert_eq!(page_id, packed(base_x, base_z));
                        assert_eq!(index, i as usize + 32 * j as usize);
                        assert!(index < PAGE_SLOTS);
                        assert!(seen.insert((page_id, index)), "alias at ({qx},{qz})");
                    }
                }
                assert_eq!(seen.len(), PAGE_SLOTS);
            }
        }
        // Arbitrary unaligned keys keep every bit outside the index mask, so
        // each key maps to a unique (page, cell), including negatives and i64 extremes.
        let keys = [
            0_i64,
            1,
            2,
            3,
            4,
            -1,
            -2,
            -3,
            -4,
            i64::MIN,
            i64::MAX,
            0x1234_5678_9ABC_DEF0_u64 as i64,
            i64::MIN | (1 << 2),
            i64::MAX ^ (1 << 34),
        ];
        let mut seen = std::collections::HashSet::new();
        for &key in &keys {
            let (page_id, index) = prelim_page_parts(key);
            let expected_index = (((key >> 2) & 31) + 32 * ((key >> 34) & 31)) as usize;
            assert_eq!(index, expected_index);
            assert!(index < PAGE_SLOTS);
            let reconstructed =
                page_id | (((index as i64) & 31) << 2) | ((((index as i64) >> 5) & 31) << 34);
            assert_eq!(reconstructed, key, "page parts must be bijective");
            assert!(seen.insert((page_id, index)), "alias for key {key:#x}");
        }
    }

    #[test]
    fn cache_counts_columns_handles_full_range_and_clear_invalidates() {
        let cache = PrelimCache::new();
        let entries = [
            (packed(-132, -4), i32::MIN),
            (packed(-128, -128), 0),
            (packed(124, 124), i32::MAX),
            (42, 63),
            (43, -64),
            (i64::MIN, 7),
            (i64::MAX, -7),
        ];
        for (i, &(key, value)) in entries.iter().enumerate() {
            cache.insert(i as i32 * 137, i as i32 * -251, key, value);
        }
        for &(key, value) in &entries {
            assert_eq!(cache.get(0, 0, key), Some(value), "key {key}");
        }
        assert_eq!(cache.len(), entries.len());

        // Overwriting preserves the column count and the whole i32 range.
        let (overwrite_key, _) = entries[2];
        cache.insert(0, 0, overwrite_key, -1);
        assert_eq!(cache.get(0, 0, overwrite_key), Some(-1));
        cache.insert(0, 0, overwrite_key, i32::MIN);
        assert_eq!(cache.get(0, 0, overwrite_key), Some(i32::MIN));
        assert_eq!(cache.len(), entries.len());

        // Cells sharing one page count individually, not once per page.
        let page_base = packed(-128, 12);
        let page_a = page_base | (1_i64 << 2);
        let page_b = page_base | (2_i64 << 2);
        assert_eq!(prelim_page_parts(page_base).0, prelim_page_parts(page_a).0);
        assert_eq!(prelim_page_parts(page_base).0, prelim_page_parts(page_b).0);
        cache.insert(0, 0, page_base, 10);
        cache.insert(0, 0, page_a, 11);
        cache.insert(0, 0, page_b, 12);
        assert_eq!(cache.len(), entries.len() + 3);

        let dropped = cache.clear_and_shrink();
        assert_eq!(dropped, entries.len() + 3);
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
        for &(key, _) in &entries {
            assert_eq!(cache.get(0, 0, key), None);
        }
        assert_eq!(cache.epoch(), 1);
        cache.insert(0, 0, overwrite_key, 777);
        assert_eq!(cache.get(0, 0, overwrite_key), Some(777));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn local_front_spans_negative_pages_and_clear_bumps_epoch() {
        let cache = PrelimCache::new();
        let mut local = PrelimLocalPages::new();
        let computes = AtomicUsize::new(0);
        let mut expected = FxHashMap::default();
        // A 4×4 grid of negative and positive pages: all 16 pin slots are
        // distinct (page coordinates mod 4 cover 2,3,0,1 on both axes).
        for px in -2_i32..2 {
            for pz in -2_i32..2 {
                for (dx, dz) in [(0, 0), (4, 8), (120, 116)] {
                    let qx = px * 128 + dx;
                    let qz = pz * 128 + dz;
                    let key = packed(qx, qz);
                    let value = local.get_or_init(&cache, key, || {
                        (computes.fetch_add(1, Ordering::Relaxed) as i32) * 3 - 11
                    });
                    assert!(expected.insert(key, value).is_none(), "duplicate {qx},{qz}");
                }
            }
        }
        assert_eq!(computes.load(Ordering::Relaxed), expected.len());
        // A second pass over all 16 pinned pages must hit locally: no recompute.
        for (&key, &want) in &expected {
            let value = local.get_or_init(&cache, key, || panic!("pinned page recomputed"));
            assert_eq!(value, want, "pinned value for key {key}");
        }
        assert_eq!(computes.load(Ordering::Relaxed), expected.len());

        cache.clear_and_shrink();
        assert_eq!(cache.epoch(), 1);
        let key = packed(-128, -128);
        let stale = expected[&key];
        let fresh = local.get_or_init(&cache, key, || stale + 101);
        assert_eq!(fresh, stale + 101, "clear must invalidate the local pin");
        assert_eq!(cache.get(0, 0, key), Some(fresh));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn sliding_window_evaluates_only_the_incoming_strip() {
        let cache = PrelimCache::new();
        let mut evaluated = 0;
        for (step, (x0, z0)) in [(-9, -5), (-9, -4), (-10, -4)].into_iter().enumerate() {
            // A new local front forces cross-worker reuse, even when the
            // overlap is much larger than the front itself.
            let mut local = PrelimLocalPages::new();
            for x in x0..x0 + 16 {
                for z in z0..z0 + 16 {
                    let key = packed(x * 128 + 12, z * 128 + 116);
                    let height = x * 17 - z;
                    assert_eq!(
                        local.get_or_init(&cache, key, || {
                            evaluated += 1;
                            height
                        }),
                        height
                    );
                }
            }
            assert_eq!(evaluated, 256 + step * 16);
            assert_eq!(cache.len(), 256);
        }
    }

    #[test]
    fn clear_then_concurrent_same_column_computes_once() {
        let cache = Arc::new(PrelimCache::new());
        let key = packed(-4, -132);
        cache.insert(0, 0, key, -5);
        assert_eq!(cache.get(0, 0, key), Some(-5));
        assert_eq!(cache.clear_and_shrink(), 1);
        assert_eq!(cache.get(0, 0, key), None);

        const THREADS: usize = 8;
        let computes = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(THREADS));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let cache = Arc::clone(&cache);
            let computes = Arc::clone(&computes);
            let start = Arc::clone(&start);
            let gate = Arc::clone(&gate);
            let ready_tx = ready_tx.clone();
            handles.push(std::thread::spawn(move || {
                let mut local = PrelimLocalPages::new();
                start.wait();
                local.get_or_init(&cache, key, || {
                    computes.fetch_add(1, Ordering::SeqCst);
                    let _ = ready_tx.send(());
                    let (lock, cv) = &*gate;
                    let mut open = lock.lock().unwrap();
                    while !*open {
                        open = cv.wait(open).unwrap();
                    }
                    -777
                })
            }));
        }
        drop(ready_tx);
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a worker enters the compute closure");
        // Give the other workers time to queue on the same cell's OnceLock.
        std::thread::sleep(Duration::from_millis(20));
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        for handle in handles {
            assert_eq!(handle.join().unwrap(), -777);
        }
        assert_eq!(computes.load(Ordering::SeqCst), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(0, 0, key), Some(-777));
    }
}
