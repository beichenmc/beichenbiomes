//! Multi-arena copy-on-write (`Arc<Section>`) packing and instant arena pooling.
//!
//! One immutable [`ArenaTemplate`] (wrapping an `Arc<RegionSnapshot>`) is loaded or baked
//! once in RAM, and `N` live [`ArenaInstance`]s (`arena_0..arena_{N-1}`) share 100% of its
//! untouched chunks and `Arc<Section>` arrays:
//!
//! - Reads check `dirty` first and fall straight through to the shared `ArenaTemplate` with zero
//!   allocations.
//! - Writes materialize only the touched `Chunk` in that arena's `dirty` map, and `Chunk::set_block`
//!   triggers `Arc::make_mut` ONLY on the single touched 16×16×16 `Section`.
//! - [`MultiArenaPool::reset_arena`] drops only that arena's `dirty` delta map in microseconds
//!   (`< 5 ms`, zero disk I/O), restoring 100% `Arc::ptr_eq` sharing without affecting any sibling
//!   arena.

use std::sync::Arc;
use std::time::Instant;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::light::LightData;
use mc_world::section::Section;
use rustc_hash::FxHashMap;

use crate::snapshot::{
    ChunkSnapshot, RegionSnapshot, RestoreReport, restore_region_snapshot_to_world,
};
use crate::state::World;

/// Opaque arena slot identifier inside a [`MultiArenaPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArenaId(pub usize);

/// Shared immutable arena map indexed by relative `(cx, cz)` for `O(1)` lookup.
pub struct ArenaTemplate {
    pub name: String,
    pub snapshot: Arc<RegionSnapshot>,
    chunk_lookup: FxHashMap<ChunkPos, usize>,
    non_empty_sections: usize,
    estimated_bytes: usize,
}

impl ArenaTemplate {
    /// Wrap an `Arc<RegionSnapshot>` into an O(1)-indexed shared template.
    pub fn from_snapshot(name: impl Into<String>, snapshot: Arc<RegionSnapshot>) -> Self {
        let mut chunk_lookup =
            FxHashMap::with_capacity_and_hasher(snapshot.chunks.len(), Default::default());
        let mut non_empty_sections = 0usize;
        let mut estimated_bytes = std::mem::size_of::<RegionSnapshot>();

        for (i, cs) in snapshot.chunks.iter().enumerate() {
            chunk_lookup.insert(ChunkPos::new(cs.rel_cx, cs.rel_cz), i);
            estimated_bytes += estimate_chunk_snapshot_bytes(cs);
            non_empty_sections += cs.sections.iter().filter(|s| s.is_some()).count();
        }

        Self {
            name: name.into(),
            snapshot,
            chunk_lookup,
            non_empty_sections,
            estimated_bytes,
        }
    }

    #[inline]
    pub fn range(&self) -> HeightRange {
        self.snapshot.range
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.snapshot.chunks.len()
    }

    #[inline]
    pub fn non_empty_sections(&self) -> usize {
        self.non_empty_sections
    }

    #[inline]
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    #[inline]
    pub fn chunk_snapshot(&self, rel_cp: ChunkPos) -> Option<&ChunkSnapshot> {
        let &idx = self.chunk_lookup.get(&rel_cp)?;
        self.snapshot.chunks.get(idx)
    }
}

/// Result of resetting one [`ArenaInstance`] back to the pristine template.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArenaResetReport {
    pub id: usize,
    pub dirty_chunks_cleared: usize,
    pub private_sections_dropped: usize,
    pub elapsed_us: u64,
}

/// Result of resetting every arena in a [`MultiArenaPool`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiArenaResetReport {
    pub arenas_reset: usize,
    pub total_dirty_chunks_cleared: usize,
    pub total_private_sections_dropped: usize,
    pub elapsed_us: u64,
}

/// Per-arena CoW accounting snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArenaStats {
    pub id: ArenaId,
    pub name: String,
    pub template_name: String,
    pub in_use: bool,
    pub dirty_chunks: usize,
    pub shared_sections: usize,
    pub private_cow_sections: usize,
    pub estimated_private_bytes: usize,
}

/// Pool-wide CoW memory & sharing summary across all simultaneous arenas.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiArenaStats {
    pub arena_count: usize,
    pub in_use_count: usize,
    pub template_count: usize,
    pub total_chunk_slots: usize,
    pub dirty_chunks: usize,
    pub shared_sections: usize,
    pub private_cow_sections: usize,
    pub estimated_template_bytes: usize,
    pub estimated_private_bytes: usize,
    pub estimated_naive_clone_bytes: usize,
    pub memory_savings_pct: f64,
    pub per_arena: Vec<ArenaStats>,
}

/// One isolated live arena backed by a shared [`ArenaTemplate`] with sparse CoW `dirty` chunks.
pub struct ArenaInstance {
    pub id: ArenaId,
    pub name: String,
    pub template: Arc<ArenaTemplate>,
    pub origin_cx: i32,
    pub origin_cz: i32,
    pub in_use: bool,
    dirty: FxHashMap<ChunkPos, Chunk>,
}

impl ArenaInstance {
    pub fn new(
        id: ArenaId,
        name: impl Into<String>,
        template: Arc<ArenaTemplate>,
        origin_cx: i32,
        origin_cz: i32,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            template,
            origin_cx,
            origin_cz,
            in_use: false,
            dirty: FxHashMap::default(),
        }
    }

    #[inline]
    pub fn range(&self) -> HeightRange {
        self.template.range()
    }

    #[inline]
    pub fn dirty_chunk_count(&self) -> usize {
        self.dirty.len()
    }

    #[inline]
    fn to_rel(&self, world_cp: ChunkPos) -> ChunkPos {
        ChunkPos::new(world_cp.x - self.origin_cx, world_cp.z - self.origin_cz)
    }

    /// Read block at world `pos`: checks sparse `dirty` overrides first, else reads directly from
    /// the shared [`ArenaTemplate`] with zero allocations.
    #[inline]
    pub fn get_block(&self, pos: BlockPos) -> BlockState {
        let range = self.template.range();
        if !range.contains_y(pos.y) {
            return BlockState::AIR;
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if let Some(chunk) = self.dirty.get(&cp) {
            return chunk.get_block(pos);
        }
        let rel = self.to_rel(cp);
        let Some(cs) = self.template.chunk_snapshot(rel) else {
            return BlockState::AIR;
        };
        let sec_idx = ((pos.y - range.min_y) >> 4) as usize;
        cs.sections
            .get(sec_idx)
            .and_then(|s| s.as_deref())
            .map(|s| s.get_block(pos.x as usize & 15, pos.y as usize & 15, pos.z as usize & 15))
            .unwrap_or(BlockState::AIR)
    }

    /// Mutate block at world `pos` using lazy chunk + `Arc::make_mut` section Copy-on-Write.
    ///
    /// No-op writes (identical state) allocate nothing. First real mutation on a chunk clones only
    /// the chunk shell with `Arc::clone` on all sections, and `Chunk::set_block` calls
    /// `Arc::make_mut` ONLY on the single touched 16×16×16 `Section`.
    pub fn set_block(&mut self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        let range = self.template.range();
        if !range.contains_y(pos.y) {
            return None;
        }
        let current = self.get_block(pos);
        if current == state {
            return None;
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let chunk = if let Some(c) = self.dirty.get_mut(&cp) {
            c
        } else {
            let rel = self.to_rel(cp);
            let mut c = Chunk::new(cp, range);
            if let Some(cs) = self.template.chunk_snapshot(rel) {
                // O(1) Arc refcount bumps — untouched sections stay 100% shared!
                c.sections = cs.sections.clone();
                c.heightmaps = cs.heightmaps.clone();
                c.light = cs.light.clone();
                c.sky_sources = cs.sky_sources.clone();
                let base_x = cp.x * 16;
                let base_z = cp.z * 16;
                c.block_entities = cs
                    .block_entities
                    .iter()
                    .map(|(rp, tag)| {
                        let wx = base_x + rp.x;
                        let wz = base_z + rp.z;
                        let mut t = tag.clone();
                        t.put_int("x", wx);
                        t.put_int("z", wz);
                        (BlockPos::new(wx, rp.y, wz), t)
                    })
                    .collect();
            }
            c.status = "minecraft:full".into();
            c.light_correct = true;
            self.dirty.entry(cp).or_insert(c)
        };
        chunk.set_block(pos, state)
    }

    /// Inspect the live `Option<&Arc<Section>>` for `(world_cp, sec_idx)`.
    pub fn section_arc(&self, world_cp: ChunkPos, sec_idx: usize) -> Option<&Arc<Section>> {
        if let Some(c) = self.dirty.get(&world_cp) {
            return c.sections.get(sec_idx).and_then(|s| s.as_ref());
        }
        let rel = self.to_rel(world_cp);
        self.template
            .chunk_snapshot(rel)
            .and_then(|cs| cs.sections.get(sec_idx))
            .and_then(|s| s.as_ref())
    }

    /// Returns `true` when `(world_cp, sec_idx)` still points (`Arc::ptr_eq`) to the shared
    /// [`ArenaTemplate`] section (or both are `None`).
    pub fn is_section_shared(&self, world_cp: ChunkPos, sec_idx: usize) -> bool {
        let Some(c) = self.dirty.get(&world_cp) else {
            return true;
        };
        let rel = self.to_rel(world_cp);
        let tpl_sec = self
            .template
            .chunk_snapshot(rel)
            .and_then(|cs| cs.sections.get(sec_idx))
            .and_then(|s| s.as_ref());
        match (c.sections.get(sec_idx).and_then(|s| s.as_ref()), tpl_sec) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Stamp or reset this arena's template cleanly into a live server [`World`] (sharing
    /// `Arc<Section>` pointers directly, preserving block entities, evicting stale live BE/halo
    /// state, and skipping untouched chunks via `Arc::ptr_eq`).
    pub fn sync_template_to_world(
        &self,
        world: &mut World,
        mark_dirty: bool,
    ) -> Result<RestoreReport, String> {
        restore_region_snapshot_to_world(
            &self.template.snapshot,
            world,
            self.origin_cx,
            self.origin_cz,
            mark_dirty,
        )
    }

    /// Instantly drop only this arena's private `dirty` chunks, restoring 100% `Arc::ptr_eq`
    /// sharing with zero disk I/O and zero impact on sibling arenas.
    pub fn reset(&mut self) -> ArenaResetReport {
        let t0 = Instant::now();
        let st = self.stats();
        let dirty_chunks_cleared = self.dirty.len();
        self.dirty.clear();
        self.in_use = false;
        ArenaResetReport {
            id: self.id.0,
            dirty_chunks_cleared,
            private_sections_dropped: st.private_cow_sections,
            elapsed_us: t0.elapsed().as_micros() as u64,
        }
    }

    /// Compute shared vs private CoW section counts and estimated memory for this arena.
    pub fn stats(&self) -> ArenaStats {
        let total_non_empty = self.template.non_empty_sections();
        let mut private_cow_sections = 0usize;
        let mut estimated_private_bytes = 0usize;
        let mut shared_in_dirty_dropped = 0usize;

        for (cp, c) in &self.dirty {
            estimated_private_bytes += std::mem::size_of::<Chunk>() + estimate_light_bytes(&c.light);
            let rel = self.to_rel(*cp);
            let tpl_cs = self.template.chunk_snapshot(rel);
            for (idx, sec_opt) in c.sections.iter().enumerate() {
                let tpl_sec = tpl_cs.and_then(|cs| cs.sections.get(idx)).and_then(|s| s.as_ref());
                match (sec_opt.as_ref(), tpl_sec) {
                    (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
                    (Some(a), Some(_)) => {
                        private_cow_sections += 1;
                        shared_in_dirty_dropped += 1;
                        estimated_private_bytes += estimate_section_bytes(a);
                    }
                    (Some(a), None) => {
                        private_cow_sections += 1;
                        estimated_private_bytes += estimate_section_bytes(a);
                    }
                    (None, Some(_)) => {
                        shared_in_dirty_dropped += 1;
                    }
                    (None, None) => {}
                }
            }
        }

        let shared_sections = total_non_empty.saturating_sub(shared_in_dirty_dropped);
        ArenaStats {
            id: self.id,
            name: self.name.clone(),
            template_name: self.template.name.clone(),
            in_use: self.in_use,
            dirty_chunks: self.dirty.len(),
            shared_sections,
            private_cow_sections,
            estimated_private_bytes,
        }
    }
}

/// Pool managing `N` simultaneous isolated CoW arenas backed by shared [`ArenaTemplate`]s.
#[derive(Default)]
pub struct MultiArenaPool {
    templates: FxHashMap<String, Arc<ArenaTemplate>>,
    arenas: Vec<ArenaInstance>,
}

impl MultiArenaPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a shared immutable snapshot under `template_name`.
    pub fn register_snapshot(
        &mut self,
        template_name: impl Into<String>,
        snapshot: Arc<RegionSnapshot>,
    ) -> Arc<ArenaTemplate> {
        let name = template_name.into();
        let tpl = Arc::new(ArenaTemplate::from_snapshot(name.clone(), snapshot));
        self.templates.insert(name, Arc::clone(&tpl));
        tpl
    }

    pub fn template(&self, name: &str) -> Option<&Arc<ArenaTemplate>> {
        self.templates.get(name)
    }

    /// Spawn one new [`ArenaInstance`] backed by `template_name` (zero chunk/section copies).
    pub fn spawn_arena(
        &mut self,
        template_name: &str,
        arena_name: impl Into<String>,
        origin_cx: i32,
        origin_cz: i32,
    ) -> Result<ArenaId, String> {
        let tpl = self
            .templates
            .get(template_name)
            .cloned()
            .ok_or_else(|| format!("unknown arena template {template_name:?}"))?;
        let id = ArenaId(self.arenas.len());
        self.arenas.push(ArenaInstance::new(id, arena_name, tpl, origin_cx, origin_cz));
        Ok(id)
    }

    /// Spawn `count` arenas (`{template_name}_0..{template_name}_{count-1}`) sharing one template.
    pub fn spawn_batch(
        &mut self,
        template_name: &str,
        count: usize,
        origin_cx: i32,
        origin_cz: i32,
    ) -> Result<Vec<ArenaId>, String> {
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            ids.push(self.spawn_arena(
                template_name,
                format!("{template_name}_{i}"),
                origin_cx,
                origin_cz,
            )?);
        }
        Ok(ids)
    }

    /// Acquire the first free (`!in_use`) arena backed by `template_name` and mark it active.
    pub fn acquire_free(&mut self, template_name: &str) -> Option<ArenaId> {
        let arena = self
            .arenas
            .iter_mut()
            .find(|a| !a.in_use && a.template.name == template_name)?;
        arena.in_use = true;
        Some(arena.id)
    }

    /// Release an arena back to the pool and instantaneously reset all its dirty CoW chunks.
    pub fn release_and_reset(&mut self, id: ArenaId) -> Result<ArenaResetReport, String> {
        self.reset_arena(id)
    }

    pub fn reset_arena(&mut self, id: ArenaId) -> Result<ArenaResetReport, String> {
        let arena = self
            .arenas
            .get_mut(id.0)
            .ok_or_else(|| format!("unknown arena id {}", id.0))?;
        Ok(arena.reset())
    }

    /// Reset every arena in the pool.
    pub fn reset_all(&mut self) -> MultiArenaResetReport {
        let t0 = Instant::now();
        let mut total_dirty_chunks_cleared = 0usize;
        let mut total_private_sections_dropped = 0usize;
        for a in &mut self.arenas {
            let r = a.reset();
            total_dirty_chunks_cleared += r.dirty_chunks_cleared;
            total_private_sections_dropped += r.private_sections_dropped;
        }
        MultiArenaResetReport {
            arenas_reset: self.arenas.len(),
            total_dirty_chunks_cleared,
            total_private_sections_dropped,
            elapsed_us: t0.elapsed().as_micros() as u64,
        }
    }

    pub fn arena(&self, id: ArenaId) -> Option<&ArenaInstance> {
        self.arenas.get(id.0)
    }

    pub fn arena_mut(&mut self, id: ArenaId) -> Option<&mut ArenaInstance> {
        self.arenas.get_mut(id.0)
    }

    pub fn len(&self) -> usize {
        self.arenas.len()
    }

    pub fn is_empty(&self) -> bool {
        self.arenas.is_empty()
    }

    /// Compute shared vs private CoW section and memory accounting across all arenas.
    pub fn stats(&self) -> MultiArenaStats {
        let mut per_arena = Vec::with_capacity(self.arenas.len());
        let mut total_chunk_slots = 0usize;
        let mut dirty_chunks = 0usize;
        let mut shared_sections = 0usize;
        let mut private_cow_sections = 0usize;
        let mut estimated_private_bytes = 0usize;
        let mut estimated_naive_clone_bytes = 0usize;
        let mut in_use_count = 0usize;

        for a in &self.arenas {
            if a.in_use {
                in_use_count += 1;
            }
            let st = a.stats();
            total_chunk_slots += a.template.chunk_count();
            dirty_chunks += st.dirty_chunks;
            shared_sections += st.shared_sections;
            private_cow_sections += st.private_cow_sections;
            estimated_private_bytes += st.estimated_private_bytes;
            estimated_naive_clone_bytes += a.template.estimated_bytes();
            per_arena.push(st);
        }

        let estimated_template_bytes: usize =
            self.templates.values().map(|t| t.estimated_bytes()).sum();
        let total_cow_bytes = estimated_template_bytes + estimated_private_bytes;
        let memory_savings_pct = if estimated_naive_clone_bytes > 0 {
            ((estimated_naive_clone_bytes as f64 - total_cow_bytes as f64)
                / estimated_naive_clone_bytes as f64)
                * 100.0
        } else {
            0.0
        };

        MultiArenaStats {
            arena_count: self.arenas.len(),
            in_use_count,
            template_count: self.templates.len(),
            total_chunk_slots,
            dirty_chunks,
            shared_sections,
            private_cow_sections,
            estimated_template_bytes,
            estimated_private_bytes,
            estimated_naive_clone_bytes,
            memory_savings_pct,
            per_arena,
        }
    }
}

fn estimate_section_bytes(s: &Section) -> usize {
    std::mem::size_of::<Section>() + s.serialized_size() + 64
}

fn estimate_light_bytes(layers: &[mc_world::light::SectionLight]) -> usize {
    let mut total = std::mem::size_of_val(layers);
    for l in layers {
        if matches!(l.sky, LightData::Data(_)) {
            total += 2048;
        }
        if matches!(l.block, LightData::Data(_)) {
            total += 2048;
        }
    }
    total
}

fn estimate_chunk_snapshot_bytes(cs: &ChunkSnapshot) -> usize {
    let mut total = std::mem::size_of::<ChunkSnapshot>() + estimate_light_bytes(&cs.light);
    for s in cs.sections.iter().flatten() {
        total += estimate_section_bytes(s);
    }
    total += cs.block_entities.len() * 128;
    total
}
