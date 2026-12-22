//! Index the immutable membership of `STRUCTURE_STARTS`, not the outcome of
//! a bounding-box test. Live piece bounds and source order remain observable.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use mc_data::math::ChunkPos;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use super::{ChunkStatus, GenCache, GenEntry};
use crate::structure::check::fill_structure_references;

// One bit per source, x-major so increasing set bits visit z in vanilla order.
// A 17×17 dependency square always touches 3×3 of these 8×8 pages.
struct Page {
    empty: AtomicU64,
    entries: [OnceLock<Arc<GenEntry>>; 64],
}

impl Page {
    fn new() -> Self {
        Self {
            empty: AtomicU64::new(0),
            entries: std::array::from_fn(|_| OnceLock::new()),
        }
    }
}

#[derive(Default)]
pub(super) struct StartIndex {
    pages: RwLock<FxHashMap<ChunkPos, Arc<Page>>>,
    #[cfg(test)]
    pub(super) lookups: AtomicU64,
}

fn page_of(pos: ChunkPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 3, pos.z >> 3)
}

impl StartIndex {
    // Never hold the map lock across a dependency wait or start generation.
    fn window(&self, pos: ChunkPos) -> [Arc<Page>; 9] {
        let c = page_of(pos);
        let keys: [ChunkPos; 9] =
            std::array::from_fn(|i| ChunkPos::new(c.x - 1 + i as i32 / 3, c.z - 1 + i as i32 % 3));
        let pages = self.pages.read();
        if keys.iter().all(|key| pages.contains_key(key)) {
            return keys.map(|key| pages[&key].clone());
        }
        drop(pages);
        let mut pages = self.pages.write();
        keys.map(|key| {
            pages
                .entry(key)
                .or_insert_with(|| Arc::new(Page::new()))
                .clone()
        })
    }

    /// Generation is quiescent during eviction. Dropping only affected pages
    /// also releases their entry handles, including any removed proto cores.
    pub(super) fn invalidate(&self, removed: &[Arc<GenEntry>]) {
        if !removed.is_empty() {
            let mut pages = self.pages.write();
            for entry in removed {
                pages.remove(&page_of(entry.pos));
            }
        }
    }

    pub(super) fn references(
        &self,
        cache: &GenCache,
        target: ChunkPos,
        mut ensure: impl FnMut(&Arc<GenEntry>) -> Result<(), String>,
    ) -> Result<FxHashMap<String, Vec<i64>>, String> {
        let pages = self.window(target);
        let mut lookups = 0;
        let z_offset = target.z & 7;
        let valid_z = [u8::MAX << z_offset, u8::MAX, u8::MAX >> (7 - z_offset)];
        let mut sources = Vec::new();
        // Missing and non-empty cells are both candidates. Only a *published*
        // empty shell may suppress work. There is no page-wide generation:
        // each first demand is still resolved in dx-outer, dz-inner order.
        for (i, row) in pages.chunks_exact(3).enumerate() {
            let base_x = (target.x & !7) - 8 + i as i32 * 8;
            let active: [u64; 3] = std::array::from_fn(|j| !row[j].empty.load(Ordering::Acquire));
            for x in (target.x - 8).max(base_x)..=(target.x + 8).min(base_x + 7) {
                let offset = (x - base_x) as usize * 8;
                for j in 0..3 {
                    let mut bits = (active[j] >> offset) as u8 & valid_z[j];
                    while bits != 0 {
                        let z = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let slot = offset + z;
                        let entry = row[j].entries[slot].get_or_init(|| {
                            lookups += 1;
                            cache.entry(ChunkPos::new(
                                x,
                                (target.z & !7) - 8 + j as i32 * 8 + z as i32,
                            ))
                        });
                        if !entry.completed_at_least(ChunkStatus::StructureStarts) {
                            ensure(entry)?;
                        }
                        if let Some(shell) = entry.shell.get() {
                            if shell.starts.is_empty() {
                                row[j].empty.fetch_or(1 << slot, Ordering::Release);
                            } else {
                                sources.push((entry.pos, &shell.starts));
                            }
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        self.lookups.fetch_add(lookups, Ordering::Relaxed);
        if super::cache::timing_enabled() {
            super::cache::record_reference_window(lookups);
        }
        // The helper locks starts only now, with no entry or index locks held.
        Ok(fill_structure_references(target, sources))
    }
}
