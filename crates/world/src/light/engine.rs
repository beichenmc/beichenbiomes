//! Server-side port of vanilla's light engine
//! ({LevelLightEngine,LightEngine,
//! SkyLightEngine,BlockLightEngine,LayerLightSectionStorage,
//! SkyLightSectionStorage,BlockLightSectionStorage} Java, 26.1.2).
//!
//! Differences from vanilla are structural only:
//!
//! - **Storage lives in the chunk.** Vanilla keeps `DataLayer`s in
//!   `DataLayerStorageMap` hash maps; we store them in `Chunk::light`
//!   (`[SectionLight; LIGHT_SECTIONS]`), which also fixes the old model's
//!   inability to hold light for absent content sections. Layers belonging
//!   to *unloaded* chunks (created by neighbor-count bookkeeping, or
//!   seeding into a chunk that is not loaded) live in `deferred`, mirroring
//!   vanilla writing into `updatingSectionData` for sections whose chunk is
//!   not present. `queued` mirrors `queuedSections` (retained/NBT data,
//!   consulted by `createDataLayer` but NOT by `storingLightForSection`).
//!
//! - **One writer, no double-buffering.** `updatingSectionData` /
//!   `visibleSectionData` and `changedSections` copy-on-write exist for
//!   vanilla's off-thread light engine; with the tick-thread runtime model
//!   a single store suffices. `sectionsAffectedByLightUpdates` is kept as
//!   `affected` and drained via
//!   [`LevelLightEngine::take_dirty_light_sections`].
//!
//! - **BFS queues are two parallel `Vec<i64>` with a head cursor**
//!   (`LongArrayFIFOQueue` equivalent): `enqueue` pushes (node, data),
//!   `dequeue` reads at `head++`; cleared + reused each `run_updates`, so
//!   steady-state propagation allocates nothing. No HashMap is consulted
//!   per block: `getStoredLevel`/`setStoredLevel` index the owning chunk's
//!   section array directly, with a 2-entry last-chunk memo
//!   (`LightEngine.lastChunk`, LightEngine).
//!
//! - **Propagation is split into a read and a write phase.** A BFS step looks
//!   up the owning chunk of `from` once and reads every in-chunk neighbour's
//!   light level and block state from it (`gather_increase`/`gather_decrease`),
//!   then applies the resulting writes/enqueues in vanilla's direction order
//!   (`apply_increase_*`). The chunk map was previously hashed 3-4 times per
//!   neighbour; the observable write sequence is unchanged (pinned by
//!   `engine_output_is_bit_exact_under_random_edits`).

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use rustc_hash::{FxHashMap, FxHashSet};
use crate::chunk::Chunk;
use crate::light::layer::LightData;
use crate::light::shape::{self, Dir, DIRS};
use crate::light::sources::{SkyLightSources, NEG_INF};

// ---------------------------------------------------------------------------
// `LongOpenHashSet` emulation (fastutil 8.5.x, f = 0.5) — `blockNodesToCheck`
// iterates in hash-table order, and that order is observable through the
// `setStoredLevel` write sequence and hence `sectionsAffectedByLightUpdates`
// membership. Everything else in the engine is order-blind.
// ---------------------------------------------------------------------------

/// `HashCommon.LONG_PHI` (HashCommon).
const LONG_PHI: u64 = 0x9E3779B97F4A7C15;

/// `HashCommon.mix(long)` — `x * LONG_PHI`, xor-fold 32 then 16 bits.
#[inline]
fn mix(x: i64) -> u64 {
    let mut h = (x as u64).wrapping_mul(LONG_PHI);
    h ^= h >> 32;
    h ^= h >> 16;
    h
}

/// `HashCommon.arraySize(expected, f)` — smallest power of two ≥ expected/f
/// (minimum 2).
#[inline]
fn array_size(expected: usize, f: f64) -> usize {
    ((expected as f64 / f).ceil() as usize).max(2).next_power_of_two()
}

/// `HashCommon.maxFill(n, f)` — `min(n - 1, ceil(n * f))` (`n` is a power of
/// two ≥ 2 here, so `ceil(n/2) <= n - 1` always).
#[inline]
fn max_fill(n: usize, f: f64) -> usize {
    (n - 1).min((n as f64 * f).ceil() as usize)
}

/// `LongOpenHashSet(512, 0.5f)`: open addressing on `mix`, linear probe,
/// grow when `size >= maxFill` (`rehash(arraySize(size + 1, f))`), `trim(512)`
/// after `clear()`. Keys are never 0 *as a fastutil sentinel* — a real key 0
/// lives in `has_null` (`containsNull`), iterated last.
struct NodeSet {
    key: Vec<i64>,
    has_null: bool,
    size: usize,
    /// Reused scratch for `run_updates`' drain (one buffer, zero steady-state
    /// alloc like the `Vec` queues).
    scratch: Vec<i64>,
}

impl NodeSet {
    fn new() -> Self {
        Self {
            key: vec![0; array_size(512, 0.5)],
            has_null: false,
            size: 0,
            scratch: Vec::with_capacity(512),
        }
    }

    /// `add(k)` — place, then `if (size++ >= maxFill) rehash(arraySize(size + 1, f))`.
    fn add(&mut self, k: i64) {
        if k == 0 {
            if self.has_null {
                return;
            }
            self.has_null = true;
        } else {
            let mask = self.key.len() - 1;
            let mut pos = (mix(k) as usize) & mask;
            while self.key[pos] != 0 {
                if self.key[pos] == k {
                    return;
                }
                pos = (pos + 1) & mask;
            }
            self.key[pos] = k;
        }
        if self.size >= max_fill(self.key.len(), 0.5) {
            self.size += 1;
            self.rehash(array_size(self.size + 1, 0.5));
        } else {
            self.size += 1;
        }
    }

    /// `rehash(n)` — fastutil reinserts old entries scanning slots `n-1 → 0`.
    fn rehash(&mut self, new_n: usize) {
        let old = std::mem::replace(&mut self.key, vec![0; new_n]);
        let mask = new_n - 1;
        for i in (0..old.len()).rev() {
            let k = old[i];
            if k == 0 {
                continue;
            }
            let mut pos = (mix(k) as usize) & mask;
            while self.key[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            self.key[pos] = k;
        }
    }

    /// `clear()` + `trim(512)`: shrink to `arraySize(512, f)` when larger,
    /// else just zero (HashCommon.trim semantics).
    fn clear_and_trim(&mut self) {
        let need = array_size(512, 0.5);
        if self.key.len() > need {
            self.key = vec![0; need];
        } else {
            self.key.fill(0);
        }
        self.has_null = false;
        self.size = 0;
    }

    /// `isEmpty()`.
    fn is_empty(&self) -> bool {
        self.size == 0
    }
}

// ---------------------------------------------------------------------------
// Packed coordinates — BlockPos / SectionPos.
// ---------------------------------------------------------------------------

/// `BlockPos.asLong` — x:26 @38, z:26 @12, y:12 @0.
#[inline]
pub fn block_node(x: i32, y: i32, z: i32) -> i64 {
    ((x as i64 & 0x3FF_FFFF) << 38) | ((z as i64 & 0x3FF_FFFF) << 12) | (y as i64 & 0xFFF)
}

#[inline]
pub fn node_x(n: i64) -> i32 {
    (n >> 38) as i32
}

#[inline]
pub fn node_y(n: i64) -> i32 {
    ((n << 52) >> 52) as i32
}

#[inline]
pub fn node_z(n: i64) -> i32 {
    ((n << 26) >> 38) as i32
}

/// `BlockPos.offset(node, dir)`.
#[inline]
fn node_offset(n: i64, dir: Dir) -> i64 {
    let (dx, dy, dz) = dir.step();
    block_node(node_x(n) + dx, node_y(n) + dy, node_z(n) + dz)
}

/// `SectionPos.asLong` — x:22 @42, z:22 @20, y:20 @0.
#[inline]
pub fn sec_node(x: i32, y: i32, z: i32) -> i64 {
    ((x as i64 & 0x3F_FFFF) << 42) | ((z as i64 & 0x3F_FFFF) << 20) | (y as i64 & 0xF_FFFF)
}

#[inline]
pub fn sec_x(n: i64) -> i32 {
    (n >> 42) as i32
}

#[inline]
pub fn sec_y(n: i64) -> i32 {
    ((n << 44) >> 44) as i32
}

#[inline]
pub fn sec_z(n: i64) -> i32 {
    ((n << 22) >> 42) as i32
}

/// `SectionPos.blockToSection(blockNode)` (SectionPos).
#[inline]
pub fn sec_of_block(n: i64) -> i64 {
    sec_node(node_x(n) >> 4, node_y(n) >> 4, node_z(n) >> 4)
}

/// `SectionPos.getZeroNode` — section node with y := 0 (SectionPos).
#[inline]
pub fn zero_node(n: i64) -> i64 {
    n & -0x10_0000
}

/// `SectionPos.getZeroNode(chunkX, chunkZ)`.
#[inline]
pub fn zero_node_of(x: i32, z: i32) -> i64 {
    zero_node(sec_node(x, 0, z))
}

/// `SectionPos.offset(sectionNode, dx, dy, dz)` (SectionPos).
#[inline]
fn sec_offset(n: i64, dx: i32, dy: i32, dz: i32) -> i64 {
    sec_node(sec_x(n) + dx, sec_y(n) + dy, sec_z(n) + dz)
}

/// Identity of the section neighbourhood [`around_and_at_block_pos`] visits for
/// `n`: two nodes with equal keys touch exactly the same sections.
type AroundKey = (i32, i32, i32, i32, i32, i32);

#[inline]
fn around_key(n: i64) -> AroundKey {
    let (x, y, z) = (node_x(n), node_y(n), node_z(n));
    ((x - 1) >> 4, (x + 1) >> 4, (y - 1) >> 4, (y + 1) >> 4, (z - 1) >> 4, (z + 1) >> 4)
}

/// `SectionPos.aroundAndAtBlockPos` (SectionPos) — calls `f` for the
/// section(s) containing the block or its 1-block neighbors.
fn around_and_at_block_pos(n: i64, mut f: impl FnMut(i64)) {
    let x = node_x(n);
    let y = node_y(n);
    let z = node_z(n);
    let (min_x, max_x) = ((x - 1) >> 4, (x + 1) >> 4);
    let (min_y, max_y) = ((y - 1) >> 4, (y + 1) >> 4);
    let (min_z, max_z) = ((z - 1) >> 4, (z + 1) >> 4);
    if min_x == max_x && min_y == max_y && min_z == max_z {
        f(sec_node(min_x, min_y, min_z));
    } else {
        for sx in min_x..=max_x {
            for sy in min_y..=max_y {
                for sz in min_z..=max_z {
                    f(sec_node(sx, sy, sz));
                }
            }
        }
    }
}

/// `SectionPos.blockToSectionCoord` / `sectionRelative` / `sectionToBlockCoord`.
#[inline]
fn block_to_sec(c: i32) -> i32 {
    c >> 4
}

#[inline]
fn sec_rel(c: i32) -> i32 {
    c & 15
}

#[inline]
fn sec_to_block(c: i32) -> i32 {
    c << 4
}

/// Chunk light index for a section Y: `sec_y - min_light_section`.
#[inline]
fn light_idx(chunk: &Chunk, sec_y: i32) -> Option<usize> {
    let idx = sec_y - chunk.range.min_light_section();
    (0..chunk.range.light_sections() as i32)
        .contains(&idx)
        .then_some(idx as usize)
}

/// The loaded chunk's layer slot for a section node; `None` when the chunk is
/// not loaded or the section lies outside its light range.
#[inline]
fn chunk_slot_mut<W: LightWorld + ?Sized>(world: &mut W, layer: LightLayer, node: i64) -> Option<&mut LightData> {
    let chunk = world.chunk_mut(ChunkPos { x: sec_x(node), z: sec_z(node) })?;
    let idx = light_idx(chunk, sec_y(node))?;
    let light = &mut chunk.light[idx];
    Some(match layer {
        LightLayer::Sky => &mut light.sky,
        LightLayer::Block => &mut light.block,
    })
}

// ---------------------------------------------------------------------------
// QueueEntry bit packing (LightEngine).
// ---------------------------------------------------------------------------

pub(super) mod qentry {
    /// `withLevel(base, level)`.
    #[inline]
    pub fn with_level(entry: i64, level: i32) -> i64 {
        (entry & -16) | (level as i64 & 15)
    }

    /// `decreaseAllDirections(oldFromLevel)` — directions mask 0b111111<<4.
    #[inline]
    pub fn decrease_all(level: i32) -> i64 {
        with_level(1008, level)
    }

    /// `decreaseSkipOneDirection(oldFromLevel, skip)`.
    #[inline]
    pub fn decrease_skip(level: i32, skip: super::Dir) -> i64 {
        with_level(1008 & !(1i64 << (skip.ordinal() + 4)), level)
    }

    /// `increaseSkipOneDirection(newFromLevel, fromEmptyShape, skip)`.
    #[inline]
    pub fn increase_skip(level: i32, from_empty: bool, skip: super::Dir) -> i64 {
        let mut e = 1008 & !(1i64 << (skip.ordinal() + 4));
        if from_empty {
            e |= 1024;
        }
        with_level(e, level)
    }

    /// `increaseOnlyOneDirection(newFromLevel, fromEmptyShape, direction)`.
    #[inline]
    pub fn increase_only(level: i32, from_empty: bool, dir: super::Dir) -> i64 {
        let mut e = 0i64;
        if from_empty {
            e |= 1024;
        }
        e |= 1i64 << (dir.ordinal() + 4);
        with_level(e, level)
    }

    /// `increaseLightFromEmission(newFromLevel, fromEmptyShape)`.
    #[inline]
    pub fn increase_emission(level: i32, from_empty: bool) -> i64 {
        let mut e = 1008 | 2048;
        if from_empty {
            e |= 1024;
        }
        with_level(e, level)
    }

    /// `increaseSkySourceInDirections(down, north, south, west, east)`.
    #[inline]
    pub fn sky_source(down: bool, north: bool, south: bool, west: bool, east: bool) -> i64 {
        let mut e = with_level(0, 15);
        for (on, d) in [
            (down, super::Dir::Down),
            (north, super::Dir::North),
            (south, super::Dir::South),
            (west, super::Dir::West),
            (east, super::Dir::East),
        ] {
            if on {
                e |= 1i64 << (d.ordinal() + 4);
            }
        }
        e
    }

    #[inline]
    pub fn from_level(entry: i64) -> i32 {
        (entry & 15) as i32
    }

    #[inline]
    pub fn is_from_empty_shape(entry: i64) -> bool {
        entry & 1024 != 0
    }

    #[inline]
    pub fn is_increase_from_emission(entry: i64) -> bool {
        entry & 2048 != 0
    }

    #[inline]
    pub fn should_propagate(entry: i64, dir: super::Dir) -> bool {
        entry & (1i64 << (dir.ordinal() + 4)) != 0
    }
}

/// `LightEngine.PULL_LIGHT_IN_ENTRY` (LightEngine):
/// `decreaseAllDirections(1)` = dirs<<4 | level = 0x3F0 | 1.
const PULL_LIGHT_IN: i64 = 0x3F0 | 1;
/// SkyLightEngine. Dir::Up.ordinal()=1 → bit 5.
/// REMOVE_TOP = 0x3F0|15; REMOVE (skip up) = 0x3F0 & !0x20 | 15 = 0x3DF;
/// ADD (skip up, not from-empty) = same base without emission bit.
const REMOVE_TOP_SKY_SOURCE: i64 = 0x3F0 | 15;
const REMOVE_SKY_SOURCE: i64 = 0x3D0 | 15;
const ADD_SKY_SOURCE: i64 = 0x3D0 | 15;

// ---------------------------------------------------------------------------
// LightWorld — the `LightChunkGetter`/`LevelReader` surface the engine needs.
// ---------------------------------------------------------------------------

/// World access for the light engine (`LightChunkGetter` +
/// `BlockGetter`). The server implements this over its loaded-chunk map;
/// sections of absent chunks behave like vanilla's (block reads see
/// `BEDROCK` at LightEngine, light writes land in `deferred`).
pub trait LightWorld {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk>;
    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk>;

    /// `LightEngine.getState` (LightEngine): `BEDROCK` for positions
    /// in chunks that aren't loaded (or out of the world height).
    #[inline]
    fn get_block(&self, pos: BlockPos) -> BlockState {
        let pos_c = ChunkPos { x: pos.x >> 4, z: pos.z >> 4 };
        match self.chunk(pos_c) {
            Some(c) => c.get_block(pos),
            None => bedrock(),
        }
    }
}

/// Read-only half of [`LightWorld`]: what a light *read* needs
/// (`LayerLightSectionStorage.getDataLayer` on the updating map). Vanilla's
/// `getLightValue` is a read on `LevelLightEngine`, callable from any thread
/// with the level's storage; the port keeps the same split so a `&World` can
/// answer a light read without the `&mut` that propagation tasks need.
///
/// The blanket impl covers every [`LightWorld`] (the tick thread's mutable
/// adapter), so callers that propagate keep using one type.
pub trait LightChunkView {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk>;
}

impl<T: LightWorld + ?Sized> LightChunkView for T {
    #[inline]
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        LightWorld::chunk(self, pos)
    }
}

/// One direction's outcome of the read phase of `propagateIncrease`.
#[derive(Clone, Copy)]
struct IncHit {
    dir: Dir,
    to: i64,
    new_level: i32,
    /// `isEmptyShape(toState)` for the queued entry.
    to_empty: bool,
}

/// One direction's outcome of the read phase of `propagateDecrease`.
#[derive(Clone, Copy)]
struct DecHit {
    dir: Dir,
    to: i64,
    to_level: i32,
    /// `toLevel <= oldFromLevel - 1`: the neighbour is zeroed (else re-queued
    /// as an increase source).
    zero: bool,
    /// Block layer + `zero` only: the neighbour's emission / empty-shape flag.
    to_emission: i32,
    to_empty: bool,
}

/// `BlockState` at `node` given its (already looked-up) owning chunk: the
/// default [`LightWorld::get_block`] — `bedrock()` when the chunk is not loaded.
#[inline]
fn state_in(chunk: Option<&Chunk>, node: i64) -> BlockState {
    match chunk {
        Some(c) => c.get_block(BlockPos { x: node_x(node), y: node_y(node), z: node_z(node) }),
        None => bedrock(),
    }
}

/// `Blocks.BEDROCK.defaultBlockState()` — the not-loaded block stand-in.
#[inline]
pub fn bedrock() -> BlockState {
    // Resolved once: `Block::from_name` is a string-keyed lookup and this is
    // called for every block read that lands in an unloaded chunk.
    static BEDROCK: std::sync::OnceLock<BlockState> = std::sync::OnceLock::new();
    *BEDROCK.get_or_init(|| {
        Block::from_name("minecraft:bedrock")
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    })
}

// ---------------------------------------------------------------------------
// Layer + engine plumbing.
// ---------------------------------------------------------------------------

/// Which layer an engine propagates (`LightLayer`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LightLayer {
    Sky,
    Block,
}

/// Packed per-column light section states shared across sky & block engines (M6).
/// Covers `MIN_LIGHT_SECTION..MIN_LIGHT_SECTION + MAX_LIGHT_SECTIONS` (`-5..=20`,
/// all 26 Overworld/Nether/End light sections) in a single `[u8; 26]` per chunk
/// instead of 2 × ~12 `FxHashMap<i64, i8>` entries per chunk, with an overflow map
/// for any custom out-of-range section Y.
#[derive(Default)]
struct ColumnSectionStates {
    columns: FxHashMap<ChunkPos, [u8; crate::chunk::MAX_LIGHT_SECTIONS]>,
    overflow: FxHashMap<i64, i8>,
}

impl ColumnSectionStates {
    #[inline]
    fn get(&self, node: i64) -> i8 {
        let sy = sec_y(node);
        let idx = sy - crate::chunk::MIN_LIGHT_SECTION;
        if (0..crate::chunk::MAX_LIGHT_SECTIONS as i32).contains(&idx) {
            let cp = ChunkPos::new(sec_x(node), sec_z(node));
            self.columns.get(&cp).map_or(0, |col| col[idx as usize] as i8)
        } else {
            self.overflow.get(&node).copied().unwrap_or(0)
        }
    }

    /// Update `node` to `state`, returning the previous state (`0` if absent).
    #[inline]
    fn set(&mut self, node: i64, state: i8) -> i8 {
        let sy = sec_y(node);
        let idx = sy - crate::chunk::MIN_LIGHT_SECTION;
        if (0..crate::chunk::MAX_LIGHT_SECTIONS as i32).contains(&idx) {
            let cp = ChunkPos::new(sec_x(node), sec_z(node));
            let i = idx as usize;
            if state != 0 {
                let col = self
                    .columns
                    .entry(cp)
                    .or_insert([0u8; crate::chunk::MAX_LIGHT_SECTIONS]);
                let old = col[i] as i8;
                col[i] = state as u8;
                old
            } else if let Some(col) = self.columns.get_mut(&cp) {
                let old = col[i] as i8;
                col[i] = 0;
                if col.iter().all(|&b| b == 0) {
                    self.columns.remove(&cp);
                }
                old
            } else {
                0
            }
        } else if state != 0 {
            self.overflow.insert(node, state).unwrap_or(0)
        } else {
            self.overflow.remove(&node).unwrap_or(0)
        }
    }
}

/// Per-layer engine state (`LayerLightSectionStorage` fields +
/// `LightEngine` queues). Bookkeeping maps (`columns_with_sources`,
/// `queued`, `deferred`) are engine-global like vanilla's; `section_states`
/// is shared on [`LevelLightEngine`]; the BFS path itself never touches them.
pub struct LayerEngine {
    pub layer: LightLayer,
    /// `blockNodesToCheck` — positions to `check_node` on the next run,
    /// iterated in `LongOpenHashSet` order (the order is observable through
    /// the write sequence → `sectionsAffectedByLightUpdates`).
    nodes: NodeSet,
    /// `decreaseQueue` / `increaseQueue` — parallel packed-long FIFOs with a
    /// read cursor (`LongArrayFIFOQueue` pairs).
    dec: Vec<i64>,
    dec_head: usize,
    inc: Vec<i64>,
    inc_head: usize,
    /// `columnsWithSources` — zero-node per light-enabled column.
    columns_with_sources: FxHashSet<i64>,
    /// `queuedSections` (LayerLightSectionStorage): stored
    /// (NBT-loaded) or retained layers awaiting adoption. NOT consulted by
    /// `storing_light_for_section`.
    queued: FxHashMap<i64, LightData>,
    /// Layers of sections whose chunk is not loaded — the `updatingSectionData`
    /// rows vanilla would hold for them. Consulted like real storage.
    deferred: FxHashMap<i64, LightData>,
    /// `columnsToRetainQueuedDataFor` (LayerLightSectionStorage).
    retained: FxHashSet<i64>,
    /// `toRemove` (LayerLightSectionStorage): sections whose state
    /// hit 0, swept after the queues drain (`markNewInconsistencies`) —
    /// never mid-pass, so neighbor re-bumps in the same pass win.
    to_remove: FxHashSet<i64>,
    /// `sectionsAffectedByLightUpdates` (LayerLightSectionStorage):
    /// sections whose light changed — drained by
    /// `take_dirty_light_sections` for `light_update` packets.
    affected: FxHashSet<i64>,
    /// Sections whose stored light DATA in a loaded chunk changed since the
    /// last `LevelLightEngine::take_light_changed_chunks`: a layer created,
    /// replaced or removed, or a value written that alters the wire bytes
    /// (a different nibble, or an `Empty`/`Filled` layer materialising to
    /// `Data`). Unlike `affected` — vanilla's marker, which also holds the
    /// 3x3x3 neighbourhood of every initialised section — this is exact, so
    /// the server can keep a still-valid cached chunk packet.
    changed: FxHashSet<i64>,
    /// Sections whose stored light DATA in a loaded chunk changed since the
    /// last `LevelLightEngine::take_changed_light_sections` drain. Unlike
    /// `changed` (which `run_light_init` drains per install for cache
    /// invalidation), this persists across installs in the same tick so
    /// `flush_light_updates` sends every real neighbor light change to
    /// viewers without broadcasting `affected`'s unchanged 3x3x3 fan-out.
    changed_sections: FxHashSet<i64>,
    /// Memo of the last section inserted into `changed` by `set_stored_level`
    /// (inserting a present key is a no-op). Reset on drain.
    last_changed: Option<i64>,
    /// Memo of the last section neighbourhood inserted into `affected` by
    /// `set_stored_level`. Reset on drain.
    last_around: Option<AroundKey>,
    /// had data (i32::MAX sentinel = `topSections.defaultReturnValue`).
    current_lowest_y: i32,
    /// `SkyDataLayerStorageMap.topSections` — zero-node → highest section
    /// with data + 1 (sky only).
    top_sections: FxHashMap<i64, i32>,
    /// `lastChunk` memo (LightEngine).
    memo: [(i64, Option<ChunkPos>); 2],
    /// Zero-nodes that lose `retained` at the end of the next
    /// `run_updates` — vanilla's `retainData(pos, false)` is a POST_UPDATE
    /// task (ThreadedLevelLightEngine), so the column is still
    /// retained while that run's `markNewInconsistencies` sweeps.
    pending_unretain: FxHashSet<i64>,
    /// Work counters of the last `run_updates` (profiling only — never
    /// consulted by the engine itself).
    stats: UpdateStats,
    /// When false (offline batch relight in `pregen.rs`), skip inserting into
    /// `affected` and `changed` sets that are never drained offline.
    track_dirty: bool,
    /// When false, skip populating the legacy 3×3×3 fan-out `affected` set while
    /// still tracking exact `changed` / `changed_sections` for packet cache
    /// invalidation and `light_update` broadcasts. Saves up to ~1,300 hash-set
    /// inserts per chunk install for live worlds that drain only `changed_sections`.
    track_affected: bool,
}

/// Work counters for one `run_updates` call — profiling output only.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpdateStats {
    /// `blockNodesToCheck` nodes processed (`checkNode` calls).
    pub nodes_checked: usize,
    /// Decrease+increase queue entries propagated.
    pub propagated: usize,
}

impl LayerEngine {
    fn new(layer: LightLayer) -> Self {
        Self {
            layer,
            nodes: NodeSet::new(),
            dec: Vec::with_capacity(512),
            dec_head: 0,
            inc: Vec::with_capacity(512),
            inc_head: 0,
            columns_with_sources: FxHashSet::default(),
            queued: FxHashMap::default(),
            deferred: FxHashMap::default(),
            retained: FxHashSet::default(),
            to_remove: FxHashSet::default(),
            affected: FxHashSet::default(),
            changed: FxHashSet::default(),
            changed_sections: FxHashSet::default(),
            last_changed: None,
            last_around: None,
            current_lowest_y: i32::MAX,
            top_sections: FxHashMap::default(),
            pending_unretain: FxHashSet::default(),
            memo: [(i64::MAX, None), (i64::MAX, None)],
            stats: UpdateStats::default(),
            track_dirty: true,
            track_affected: true,
        }
    }

    #[inline]
    fn is_sky(&self) -> bool {
        self.layer == LightLayer::Sky
    }

    fn clear_memo(&mut self) {
        self.memo = [(i64::MAX, None), (i64::MAX, None)];
    }

    /// `LightEngine.getChunk` with the 2-entry LRU memo (LightEngine).
    fn chunk<'w, W: LightWorld + ?Sized>(&mut self, world: &'w W, cx: i32, cz: i32) -> Option<&'w Chunk> {
        let key = ((cx as i64) << 32) | (cz as i64 & 0xFFFF_FFFF);
        for slot in &self.memo {
            if slot.0 == key {
                return slot.1.and_then(|p| world.chunk(p));
            }
        }
        let pos = ChunkPos { x: cx, z: cz };
        let found = world.chunk(pos).is_some();
        self.memo[1] = self.memo[0];
        self.memo[0] = (key, found.then_some(pos));
        world.chunk(pos)
    }

    // --- Layer existence / access -------------------------------------------
    // `LayerLightSectionStorage.getDataLayer` on the updating map.

    /// Raw slot for `sec_node`: inside a loaded chunk, or `deferred`.
    /// Split into present/absent so the deferred borrow (`&self`) never
    /// collides with the chunk borrow (`&world`).
    fn layer_present<'w, W: LightChunkView + ?Sized>(
        &self,
        world: &'w W,
        node: i64,
    ) -> Option<&'w LightData> {
        let chunk = world.chunk(ChunkPos { x: sec_x(node), z: sec_z(node) })?;
        let light = chunk.light.get(light_idx(chunk, sec_y(node))?)?;
        Some(match self.layer {
            LightLayer::Sky => &light.sky,
            LightLayer::Block => &light.block,
        })
    }

    /// The existing layer of `node`, wherever vanilla's global map holds it:
    /// the loaded chunk's slot, else a parked `deferred` row. A loaded chunk
    /// whose slot is absent must not hide a parked row (the chunk object was
    /// replaced by a reload while the row was parked).
    #[inline]
    fn stored_layer<'a, W: LightChunkView + ?Sized>(&'a self, world: &'a W, node: i64) -> Option<&'a LightData> {
        self.layer_present(world, node)
            .filter(|l| l.exists())
            .or_else(|| self.deferred.get(&node).filter(|l| l.exists()))
    }

    /// `storingLightForSection` (LayerLightSectionStorage).
    #[inline]
    fn storing<W: LightWorld + ?Sized>(&self, world: &W, node: i64) -> bool {
        self.stored_layer(world, node).is_some()
    }

    #[inline]
    fn mark_changed(&mut self, sec: i64) {
        self.changed.insert(sec);
        self.changed_sections.insert(sec);
    }

    /// `setLayer` — write a layer into its owning chunk (or `deferred`).
    fn set_layer<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64, data: LightData) {
        let layer = self.layer;
        // One row per node: a loaded chunk's slot, else `deferred`. Writing
        // either place drops the other, so a parked row can't shadow it.
        self.deferred.remove(&node);
        if let Some(slot) = chunk_slot_mut(world, layer, node) {
            if self.track_dirty && (slot.exists() || data.exists()) {
                self.mark_changed(node);
            }
            *slot = data;
        } else if data.exists() {
            self.deferred.insert(node, data);
        }
    }

    /// `markNewInconsistencies`' `toRemove` loop body (LayerLightSectionStorage:
    /// 131-141): the queued row is dropped unconditionally; the stored layer is
    /// removed, and a retained column keeps the queued row, else the stored layer,
    /// in `queued` (vanilla `queued != null ? queued : stored`).
    fn remove_layer<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        let queued = self.queued.remove(&node);
        let layer = self.layer;
        let pos = ChunkPos { x: sec_x(node), z: sec_z(node) };
        let idx = world.chunk(pos).and_then(|c| light_idx(c, sec_y(node)));
        let stored = match (world.chunk_mut(pos), idx) {
            (Some(chunk), Some(idx)) => {
                let light = &mut chunk.light[idx];
                let slot = match layer {
                    LightLayer::Sky => &mut light.sky,
                    LightLayer::Block => &mut light.block,
                };
                let taken = std::mem::take(slot);
                if self.track_dirty && taken.exists() {
                    self.mark_changed(node);
                }
                taken
            }
            _ => LightData::Absent,
        };
        let deferred = self.deferred.remove(&node);
        let stored = if stored.exists() { stored } else { deferred.unwrap_or(LightData::Absent) };
        if self.retained.contains(&zero_node(node)) {
            if let Some(q) = queued {
                self.queued.insert(node, q);
            } else if stored.exists() {
                self.queued.insert(node, stored);
            }
        }
    }

    /// `getStoredLevel` (LayerLightSectionStorage) — reads a present
    /// or deferred layer; absent reads 0 (callers guard with `storing`).
    fn get_stored_level<W: LightWorld + ?Sized>(&self, world: &W, node: i64) -> i32 {
        let sec = sec_of_block(node);
        let l = self.stored_layer(world, sec);
        match l {
            Some(l) => l.get(sec_rel(node_x(node)) as usize, sec_rel(node_y(node)) as usize, sec_rel(node_z(node)) as usize) as i32,
            None => 0,
        }
    }

    /// `storing(sec_of_block(node))` + `get_stored_level(node)` against the
    /// node's already-looked-up owning chunk (`chunk` is the loaded chunk at
    /// the node's chunk position, if any): `Some(level)` when the section
    /// stores light (a present slot, else a parked `deferred` row — exactly
    /// [`Self::stored_layer`]'s rule), `None` otherwise.
    #[inline]
    fn level_in(&self, chunk: Option<&Chunk>, node: i64) -> Option<i32> {
        let (x, y, z) = (node_x(node), node_y(node), node_z(node));
        let present = chunk.and_then(|c| {
            let light = c.light.get(light_idx(c, y >> 4)?)?;
            let l = match self.layer {
                LightLayer::Sky => &light.sky,
                LightLayer::Block => &light.block,
            };
            l.exists().then_some(l)
        });
        let l = match present {
            Some(l) => l,
            None => self.deferred.get(&sec_node(x >> 4, y >> 4, z >> 4)).filter(|l| l.exists())?,
        };
        Some(l.get(sec_rel(x) as usize, sec_rel(y) as usize, sec_rel(z) as usize) as i32)
    }

    /// `setStoredLevel` (LayerLightSectionStorage) — writes the
    /// owning section's layer and marks affected sections.
    fn set_stored_level<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64, level: i32) {
        let sec = sec_of_block(node);
        let (x, y, z) = (node_x(node), node_y(node), node_z(node));
        let layer = self.layer;
        if let Some(slot) = chunk_slot_mut(world, layer, sec)
            && slot.exists()
        {
            let (rx, ry, rz) = (sec_rel(x) as usize, sec_rel(y) as usize, sec_rel(z) as usize);
            if self.track_dirty
                && (!matches!(slot, LightData::Data(_) | LightData::DataZero) || slot.get(rx, ry, rz) != level as u8)
                && self.last_changed != Some(sec)
            {
                self.mark_changed(sec);
                self.last_changed = Some(sec);
            }
            slot.set(rx, ry, rz, level as u8);
        } else if let Some(slot) = self.deferred.get_mut(&sec) {
            slot.set(sec_rel(x) as usize, sec_rel(y) as usize, sec_rel(z) as usize, level as u8);
        } else {
            debug_assert!(false, "set_stored_level on absent layer");
            return;
        }
        // `affected` is a set: re-inserting the sections of the previous
        // write's neighbourhood is a no-op, so skip it (consecutive BFS writes
        // overwhelmingly share one neighbourhood). The memo is reset whenever
        // `affected` is drained.
        if self.track_dirty && self.track_affected {
            let key = around_key(node);
            if self.last_around != Some(key) {
                around_and_at_block_pos(node, |s| {
                    self.affected.insert(s);
                });
                self.last_around = Some(key);
            }
        }
    }

    /// Write `level` into an already-borrowed owning `chunk` (FT4: avoids
    /// re-probing `world.chunk_mut` on in-chunk BFS hits). Returns `true` when
    /// the section slot existed in `chunk`, or `false` if the caller must fall
    /// back to `set_stored_level` (for a parked `deferred` row).
    #[inline]
    fn set_stored_level_in_chunk(&mut self, chunk: &mut Chunk, node: i64, level: i32) -> bool {
        let (x, y, z) = (node_x(node), node_y(node), node_z(node));
        let Some(idx) = light_idx(chunk, y >> 4) else {
            return false;
        };
        let slot = match self.layer {
            LightLayer::Sky => &mut chunk.light[idx].sky,
            LightLayer::Block => &mut chunk.light[idx].block,
        };
        if !slot.exists() {
            return false;
        }
        let sec = sec_node(x >> 4, y >> 4, z >> 4);
        let (rx, ry, rz) = ((x & 15) as usize, (y & 15) as usize, (z & 15) as usize);
        if self.track_dirty
            && (!matches!(slot, LightData::Data(_) | LightData::DataZero) || slot.get(rx, ry, rz) != level as u8)
            && self.last_changed != Some(sec)
        {
            self.mark_changed(sec);
            self.last_changed = Some(sec);
        }
        slot.set(rx, ry, rz, level as u8);
        if self.track_dirty && self.track_affected {
            let key = around_key(node);
            if self.last_around != Some(key) {
                around_and_at_block_pos(node, |s| {
                    self.affected.insert(s);
                });
                self.last_around = Some(key);
            }
        }
        true
    }

    /// `getDataLayerToWrite` (LayerLightSectionStorage): the layer,
    /// or None when the section stores no light. A present layer marks
    /// its section affected, even when the caller writes nothing
    /// (the sky-seeding touch in `propagate_sources_sky` relies on it).
    fn with_layer_present_mut<T, W: LightWorld + ?Sized>(
        &mut self,
        world: &mut W,
        node: i64,
        f: impl FnOnce(&mut LightData) -> T,
    ) -> Option<T> {
        let layer = self.layer;
        if let Some(slot) = chunk_slot_mut(world, layer, node)
            && slot.exists()
        {
            if self.track_dirty && self.track_affected {
                self.affected.insert(node);
            }
            return Some(f(slot));
        }
        let slot = self.deferred.get_mut(&node)?;
        if !slot.exists() {
            return None;
        }
        if self.track_dirty && self.track_affected {
            self.affected.insert(node);
        }
        Some(f(slot))
    }

    // --- Section state bookkeeping (LayerLightSectionStorage) --
    // `section_states` is shared on `LevelLightEngine` (identical across sky/block);
    // `LevelLightEngine::update_section_status_node` drives `initialize_section`
    // and `remove_section` on both engines in one pass.

    /// `initializeSection` (LayerLightSectionStorage) — create the
    /// layer (`createDataLayer`) and mark neighbors affected. A pending
    /// `toRemove` entry is cancelled first (vanilla: `toRemove.remove`
    /// returns true → skip re-creation, the row never left).
    fn initialize_section<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        // `if (!toRemove.remove(node)) { … markSectionAndNeighborsAsAffected }`
        // (LayerLightSectionStorage): a cancelled removal
        // skips the creation, `onNodeAdded` and the affected marks alike.
        if self.to_remove.remove(&node) {
            return;
        }
        if !self.storing(world, node) {
            let data = self.create_data_layer(world, node);
            self.set_layer(world, node, data);
        }
        self.on_node_added(world, node);
        // markSectionAndNeighborsAsAffected (LayerLightSectionStorage).
        if self.track_dirty && self.track_affected {
            let (x, y, z) = (sec_x(node), sec_y(node), sec_z(node));
            for dz in -1..=1 {
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        self.affected.insert(sec_node(x + dx, y + dy, z + dz));
                    }
                }
            }
        }
    }

    /// `removeSection` (LayerLightSectionStorage): the row goes to
    /// `to_remove` and nothing else. The layer is only dropped by
    /// `sweep_removed` after the queues drain, so neighbor re-bumps in the
    /// same pass win. Vanilla marks no section affected here.
    fn remove_section(&mut self, node: i64) {
        self.to_remove.insert(node);
    }
    /// `createDataLayer` (LayerLightSectionStorage + Sky). A
    /// queued row is adopted here and consumed: vanilla hands out the queued
    /// object itself, mutates it in place within the run, and its
    /// `markNewInconsistencies` pass then finds the identical layer and drops
    /// the queued entry without writing it back. Consuming it here keeps
    /// that pass from overwriting light propagated into the adopted layer.
    fn create_data_layer<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) -> LightData {
        if let Some(q) = self.queued.remove(&node) {
            return q;
        }
        if !self.is_sky() {
            // BlockLightSectionStorage: `createDataLayer` = new DataLayer().
            return LightData::Empty;
        }
        // SkyLightSectionStorage.createDataLayer (SkyLightSectionStorage):
        // copy the bottom row of the lowest layer above (`repeatFirstLayer`);
        // scan upward only to `top` (`top_sections` guarantees a layer below
        // top — anything else is a bookkeeping gap, fall back to full sky).
        let top = self.top_section_of(node);
        if top != self.current_lowest_y && sec_y(node) < top {
            let mut above = sec_offset(node, 0, 1, 0);
            while sec_y(above) < top {
                if let Some(l) = self.stored_layer(world, above) {
                    return repeat_first_layer(l);
                }
                above = sec_offset(above, 0, 1, 0);
            }
            return LightData::Filled(15);
        }
        if self.light_on_in_section(node) {
            LightData::Filled(15)
        } else {
            LightData::Empty
        }
    }

    /// `lightOnInSection` (LayerLightSectionStorage).
    #[inline]
    fn light_on_in_section(&self, node: i64) -> bool {
        self.columns_with_sources.contains(&zero_node(node))
    }

    /// `setLightEnabled(zeroNode, enable)` (LayerLightSectionStorage).
    fn set_light_enabled_raw(&mut self, zero: i64, enable: bool) {
        if enable {
            self.columns_with_sources.insert(zero);
        } else {
            self.columns_with_sources.remove(&zero);
        }
    }

    // --- SkyLightSectionStorage extras ---------------------------------------

    /// `topSections.get(zeroNode)` with `currentLowestY` default.
    fn top_section_of(&self, node: i64) -> i32 {
        self.top_sections.get(&zero_node(node)).copied().unwrap_or(self.current_lowest_y)
    }

    /// `hasLightDataAtOrBelow(sectionY)` (SkyLightSectionStorage).
    fn has_data_at_or_below(&self, section_y: i32) -> bool {
        section_y >= self.current_lowest_y
    }

    /// `isAboveData(sectionNode)` (SkyLightSectionStorage).
    fn is_above_data(&self, node: i64) -> bool {
        let top = self.top_section_of(node);
        top == self.current_lowest_y || sec_y(node) >= top
    }

    /// `onNodeAdded` (SkyLightSectionStorage) — sky only.
    fn on_node_added<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        if !self.is_sky() {
            return;
        }
        let y = sec_y(node);
        if self.current_lowest_y > y {
            self.current_lowest_y = y;
        }
        let znode = zero_node(node);
        let old_top = self.top_sections.get(&znode).copied().unwrap_or(self.current_lowest_y);
        if old_top < y + 1 {
            self.top_sections.insert(znode, y + 1);
        }
        let _ = world;
    }

    /// `onNodeRemoved` (SkyLightSectionStorage) — sky only.
    fn on_node_removed<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        if !self.is_sky() {
            return;
        }
        let znode = zero_node(node);
        let mut y = sec_y(node);
        let top = self.top_sections.get(&znode).copied().unwrap_or(self.current_lowest_y);
        if top != y + 1 {
            return;
        }
        // Walk down for the new top.
        let mut n = node;
        while !self.storing(world, n) && self.has_data_at_or_below(y) {
            n = sec_offset(n, 0, -1, 0);
            y -= 1;
        }
        if self.storing(world, n) {
            self.top_sections.insert(znode, y + 1);
        } else {
            self.top_sections.remove(&znode);
        }
    }

    // --- Queue operations (LightEngine) -------------------------

    #[inline]
    fn enqueue_decrease(&mut self, from: i64, data: i64) {
        self.dec.push(from);
        self.dec.push(data);
    }

    #[inline]
    fn enqueue_increase(&mut self, from: i64, data: i64) {
        self.inc.push(from);
        self.inc.push(data);
    }

    /// `LightEngine.hasLightWork` (LightEngine): queued nodes,
    /// non-empty BFS queues, or pending storage inconsistencies
    /// (`hasInconsistencies` — our proxies are `to_remove` plus un-adopted
    /// `queued` rows).
    #[inline]
    fn has_light_work(&self) -> bool {
        !self.nodes.is_empty()
            || self.dec_head < self.dec.len()
            || self.inc_head < self.inc.len()
            || !self.to_remove.is_empty()
            || !self.queued.is_empty()
    }
}

/// `repeatFirstLayer` (SkyLightSectionStorage): copy `data`'s first
/// (bottom, y=0) 128-byte row to all 16 rows — the light a section inherits
/// from the one above it.
pub(super) fn repeat_first_layer(data: &LightData) -> LightData {
    if data.is_homogeneous() || matches!(data, LightData::DataZero) {
        return data.clone();
    }
    let LightData::Data(d) = data else { return data.clone() };
    let mut out = Box::new([0u8; crate::light::LAYER_BYTES]);
    for i in 0..16 {
        out[i * 128..(i + 1) * 128].copy_from_slice(&d[..128]);
    }
    LightData::from_bytes(out)
}

// ---------------------------------------------------------------------------
// Propagation — LightEngine.runLightUpdates + per-layer propagators.
// ---------------------------------------------------------------------------

impl LayerEngine {
    /// `LightEngine.runLightUpdates` (LightEngine) minus the
    /// threaded bits: check every queued node (in `LongOpenHashSet`
    /// order), drain decreases, then increases, then the storage sweep;
    /// POST tasks (`pending_unretain`) run last.
    fn run_updates<W: LightWorld + ?Sized>(&mut self, world: &mut W) -> usize {
        // Fast path for already-lit chunk installs where no nodes, propagation
        // entries, removals, or queued layers are pending: skip scanning and
        // zeroing the 8 KiB `nodes.key` table and only retire `pending_unretain`.
        if !self.has_light_work() {
            self.stats.nodes_checked = 0;
            self.stats.propagated = 0;
            if !self.pending_unretain.is_empty() {
                for zero in std::mem::take(&mut self.pending_unretain) {
                    self.retained.remove(&zero);
                }
            }
            return 0;
        }
        // `blockNodesToCheck` iterator → `clear()` + `trim(512)`
        // (LightEngine).
        if self.nodes.is_empty() {
            self.stats.nodes_checked = 0;
        } else {
            self.nodes.scratch.clear();
            self.nodes.scratch.extend(
                self.nodes
                    .key
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&k| k != 0)
                    .chain(self.nodes.has_null.then_some(0)),
            );
            let nodes = std::mem::take(&mut self.nodes.scratch);
            self.nodes.clear_and_trim();
            self.stats.nodes_checked = nodes.len();
            for node in nodes {
                match self.layer {
                    LightLayer::Sky => self.check_node_sky(world, node),
                    LightLayer::Block => self.check_node_block(world, node),
                }
            }
        }
        let mut count = 0;
        // propagateDecreases (LightEngine).
        while self.dec_head < self.dec.len() {
            let from = self.dec[self.dec_head];
            let data = self.dec[self.dec_head + 1];
            self.dec_head += 2;
            count += 1;
            match self.layer {
                LightLayer::Sky => self.propagate_decrease_sky(world, from, data),
                LightLayer::Block => self.propagate_decrease_block(world, from, data),
            }
        }
        self.dec.clear();
        self.dec_head = 0;
        // propagateIncreases (LightEngine). The interior fast path holds
        // the last looked-up chunk across consecutive entries: queued
        // neighbours overwhelmingly share a chunk, so this turns their
        // per-entry `chunk_mut` hash probe into a position compare. The
        // hold is dropped before every general-path iteration and before
        // the sweep below, so no entry ever sees a chunk borrowed across
        // a world mutation it did not make itself (the borrow checker
        // enforces the drop: `world` is unusable while the hold lives).
        let mut held_chunk: Option<(ChunkPos, &mut Chunk)> = None;
        while self.inc_head < self.inc.len() {
            let from = self.inc[self.inc_head];
            let data = self.inc[self.inc_head + 1];
            self.inc_head += 2;
            count += 1;
            let target = qentry::from_level(data);
            let x = node_x(from);
            let y = node_y(from);
            let z = node_z(from);
            let lx = (x & 15) as usize;
            let ly = (y & 15) as usize;
            let lz = (z & 15) as usize;
            let own_pos = ChunkPos { x: x >> 4, z: z >> 4 };

            // Interior XZ nodes keep all six neighbours in one chunk. Reuse
            // its borrow for adjacent entries, releasing it before the general
            // path. The same-section path writes the materialized nibble slice
            // directly, without repeated `Arc::make_mut` calls.
            if lx > 0 && lx < 15 && lz > 0 && lz < 15 {
                if !matches!(&held_chunk, Some((p, _)) if *p == own_pos) {
                    held_chunk = world.chunk_mut(own_pos).map(|c| (own_pos, c));
                }
                if let Some((_, chunk)) = held_chunk.as_mut()
                    && let Some(l_idx) = light_idx(chunk, y >> 4)
                    && match self.layer {
                        LightLayer::Sky => chunk.light[l_idx].sky.exists(),
                        LightLayer::Block => chunk.light[l_idx].block.exists(),
                    }
                {
                    let chunk = &mut **chunk;
                    let from_level = match self.layer {
                        LightLayer::Sky => chunk.light[l_idx].sky.get(lx, ly, lz) as i32,
                        LightLayer::Block => chunk.light[l_idx].block.get(lx, ly, lz) as i32,
                    };
                    if qentry::is_increase_from_emission(data) && from_level < target {
                        self.set_stored_level_in_chunk(chunk, from, target);
                        if ly > 0 && ly < 15 {
                            self.propagate_increase_same_section(chunk, l_idx, x, y, z, data, target);
                        } else {
                            self.propagate_increase_in_chunk(chunk, from, data, target);
                        }
                    } else if from_level == target {
                        if ly > 0 && ly < 15 {
                            self.propagate_increase_same_section(
                                chunk, l_idx, x, y, z, data, from_level,
                            );
                        } else {
                            self.propagate_increase_in_chunk(chunk, from, data, from_level);
                        }
                    }
                    continue;
                }
            }
            held_chunk = None;

            // General path (chunk borders or absent/deferred chunks):
            // One chunk lookup serves `from`'s own level and (in the common
            // no-write case) the whole neighbour scan.
            let own = world.chunk(own_pos);
            let from_level = self.level_in(own, from).unwrap_or(0);
            if qentry::is_increase_from_emission(data) && from_level < target {
                // Emission seed: raise `from` first (a write), then propagate.
                self.set_stored_level(world, from, target);
                match self.layer {
                    LightLayer::Sky => self.propagate_increase_sky(world, from, data, target),
                    LightLayer::Block => self.propagate_increase_block(world, from, data, target),
                }
            } else if from_level == target {
                let empty_below = match self.layer {
                    LightLayer::Sky => self.count_empty_sections_below_if_at_border(&*world, from),
                    LightLayer::Block => 0,
                };
                let hits = self.gather_increase(&*world, own, from, data, from_level);
                match self.layer {
                    LightLayer::Sky => self.apply_increase_sky(world, own_pos, hits, empty_below),
                    LightLayer::Block => self.apply_increase_block(world, own_pos, hits),
                }
            }
        }
        self.inc.clear();
        self.inc_head = 0;
        self.clear_memo();
        // `markNewInconsistencies` sweep (LayerLightSectionStorage):
        // drop layers whose state hit 0 and nobody re-added.
        self.sweep_removed(world);
        // POST_UPDATE tasks (ThreadedLevelLightEngine.runUpdate):
        // `retainData(pos, false)` lands after the sweep it protects.
        for zero in std::mem::take(&mut self.pending_unretain) {
            self.retained.remove(&zero);
        }
        self.stats.propagated = count;
        count
    }

    /// `markNewInconsistencies` (LayerLightSectionStorage).
    fn sweep_removed<W: LightWorld + ?Sized>(&mut self, world: &mut W) {
        if self.to_remove.is_empty() && self.queued.is_empty() {
            return;
        }
        // Pass 1: every `toRemove` row loses its queued and stored
        // layers (a retained column keeps one in `queued`). `toRemove` holds
        // only state-0 rows: `initialize_section` cancels a removal when the
        // state comes back.
        let pending = std::mem::take(&mut self.to_remove);
        for &node in &pending {
            self.remove_layer(world, node);
        }
        // Pass 2: `onNodeRemoved` after every layer is gone, so the
        // sky top-section walk sees the whole batch as removed.
        for &node in &pending {
            self.on_node_removed(world, node);
        }
        // Pass 3: a queued row adopts into a section that stores
        // light (`storingLightForSection` = a layer exists). Vanilla marks the
        // section changed, not affected.
        let nodes: Vec<i64> = self.queued.keys().copied().collect();
        for node in nodes {
            if !self.storing(world, node) {
                continue;
            }
            if let Some(data) = self.queued.remove(&node) {
                self.set_layer(world, node, data);
            }
        }
    }

    // --- BlockLightEngine ---------------------------------------------------

    /// `BlockLightEngine.checkNode` (BlockLightEngine).
    fn check_node_block<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        let sec = sec_of_block(node);
        if !self.storing(world, sec) {
            return;
        }
        let pos = BlockPos { x: node_x(node), y: node_y(node), z: node_z(node) };
        let state = world.get_block(pos);
        let emission = self.get_emission(node, state);
        let old = self.get_stored_level(world, node);
        if emission < old {
            self.set_stored_level(world, node, 0);
            self.enqueue_decrease(node, qentry::decrease_all(old));
        } else {
            self.enqueue_decrease(node, PULL_LIGHT_IN);
        }
        if emission > 0 {
            self.enqueue_increase(
                node,
                qentry::increase_emission(emission, shape::light_props(state).is_empty_shape()),
            );
        }
    }

    /// `getEmission` (BlockLightEngine): emission when the column's
    /// light is enabled, else 0.
    #[inline]
    fn get_emission(&self, node: i64, state: BlockState) -> i32 {
        let emission = shape::light_props(state).emission() as i32;
        if emission > 0 && self.light_on_in_section(sec_of_block(node)) {
            emission
        } else {
            0
        }
    }

    /// Same-section interior increase propagation (`lx, ly, lz in 1..15`):
    /// disjointly borrows `chunk.sections` (immutable) and `chunk.light[l_idx]`
    /// (mutable) so all 6 directions read blocks, compare light, materialize at
    /// most once, and write nibbles directly into `&mut [u8; 2048]`.
    #[inline]
    fn propagate_increase_same_section(
        &mut self,
        chunk: &mut Chunk,
        l_idx: usize,
        x: i32,
        y: i32,
        z: i32,
        data: i64,
        from_level: i32,
    ) {
        let lx = (x & 15) as usize;
        let ly = (y & 15) as usize;
        let lz = (z & 15) as usize;
        let max_new = from_level - 1;
        let from_empty = qentry::is_from_empty_shape(data);
        let sec_blocks = chunk
            .section_index(y)
            .and_then(|si| chunk.sections[si].as_deref())
            .filter(|s| !s.has_only_air());
        let sec_light = match self.layer {
            LightLayer::Sky => &mut chunk.light[l_idx].sky,
            LightLayer::Block => &mut chunk.light[l_idx].block,
        };
        let sec = sec_node(x >> 4, y >> 4, z >> 4);
        let mut from_state_props: Option<(BlockState, shape::LightProps)> = None;
        // Fast path: when `sec_light` is already a uniquely-owned materialized buffer
        // (the common case for active BFS sections), read & write nibbles directly
        // without repeated `LightData` dispatch or `Arc::make_mut`.
        if let LightData::Data(d) = sec_light
            && let Some(b) = std::sync::Arc::get_mut(d)
        {
            for dir in DIRS {
                if !qentry::should_propagate(data, dir) {
                    continue;
                }
                let (dx, dy, dz) = dir.step();
                let tx = (lx as i32 + dx) as usize;
                let ty = (ly as i32 + dy) as usize;
                let tz = (lz as i32 + dz) as usize;
                let index = crate::light::layer_index(tx, ty, tz);
                let to_level = ((b[index >> 1] >> ((index & 1) * 4)) & 0xF) as i32;
                if max_new <= to_level {
                    continue;
                }
                let (new_level, to_empty) = if let Some(sb) = sec_blocks {
                    let to_state = sb.get_block(tx, ty, tz);
                    let tp = shape::light_props(to_state);
                    let nl = from_level - tp.opacity();
                    if nl <= to_level {
                        continue;
                    }
                    if from_empty {
                        if shape::shape_occludes_from_empty(to_state, tp, dir) {
                            continue;
                        }
                    } else {
                        let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                            let st = sb.get_block(lx, ly, lz);
                            (st, shape::light_props(st))
                        });
                        if shape::shape_occludes_with_props(fs, fp, to_state, tp, dir) {
                            continue;
                        }
                    }
                    (nl, tp.is_empty_shape())
                } else {
                    (max_new, true)
                };

                let to = block_node(x + dx, y + dy, z + dz);
                if self.track_dirty && self.last_changed != Some(sec) {
                    self.mark_changed(sec);
                    self.last_changed = Some(sec);
                }
                let byte_idx = index >> 1;
                let shift = (index & 1) * 4;
                b[byte_idx] = (b[byte_idx] & !(0xF << shift)) | ((new_level as u8 & 0xF) << shift);

                if self.track_dirty && self.track_affected {
                    let key = around_key(to);
                    if self.last_around != Some(key) {
                        around_and_at_block_pos(to, |s| {
                            self.affected.insert(s);
                        });
                        self.last_around = Some(key);
                    }
                }
                if new_level > 1 {
                    self.inc.push(to);
                    self.inc.push(qentry::increase_skip(new_level, to_empty, dir.opposite()));
                }
            }
            return;
        }

        for dir in DIRS {
            if !qentry::should_propagate(data, dir) {
                continue;
            }
            let (dx, dy, dz) = dir.step();
            let tx = (lx as i32 + dx) as usize;
            let ty = (ly as i32 + dy) as usize;
            let tz = (lz as i32 + dz) as usize;
            let index = crate::light::layer_index(tx, ty, tz);
            let to_level = sec_light.get_index(index) as i32;
            if max_new <= to_level {
                continue;
            }
            let (new_level, to_empty) = if let Some(sb) = sec_blocks {
                let to_state = sb.get_block(tx, ty, tz);
                let tp = shape::light_props(to_state);
                let nl = from_level - tp.opacity();
                if nl <= to_level {
                    continue;
                }
                if from_empty {
                    if shape::shape_occludes_from_empty(to_state, tp, dir) {
                        continue;
                    }
                } else {
                    let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                        let st = sb.get_block(lx, ly, lz);
                        (st, shape::light_props(st))
                    });
                    if shape::shape_occludes_with_props(fs, fp, to_state, tp, dir) {
                        continue;
                    }
                }
                (nl, tp.is_empty_shape())
            } else {
                // Air-only section: opacity = 1, empty occlusion shape; `from` is
                // also air so neither side can occlude.
                (max_new, true)
            };

            let to = block_node(x + dx, y + dy, z + dz);
            if self.track_dirty && self.last_changed != Some(sec) {
                self.mark_changed(sec);
                self.last_changed = Some(sec);
            }
            let b = sec_light.materialize();
            let byte_idx = index >> 1;
            let shift = (index & 1) * 4;
            b[byte_idx] = (b[byte_idx] & !(0xF << shift)) | ((new_level as u8 & 0xF) << shift);

            if self.track_dirty && self.track_affected {
                let key = around_key(to);
                if self.last_around != Some(key) {
                    around_and_at_block_pos(to, |s| {
                        self.affected.insert(s);
                    });
                    self.last_around = Some(key);
                }
            }
            if new_level > 1 {
                self.inc.push(to);
                self.inc.push(qentry::increase_skip(new_level, to_empty, dir.opposite()));
            }
        }
    }

    /// Interior XZ increase propagation crossing section Y boundary (`ly == 0 || ly == 15`):
    /// all 6 neighbours stay inside `chunk` and `empty_below == 0`.
    #[inline]
    fn propagate_increase_in_chunk(&mut self, chunk: &mut Chunk, from: i64, data: i64, from_level: i32) {
        let mut hits = [None; 6];
        let mut from_state_props: Option<(BlockState, shape::LightProps)> = None;
        let from_empty = qentry::is_from_empty_shape(data);
        let max_new = from_level - 1;
        for (slot, dir) in hits.iter_mut().zip(DIRS) {
            if !qentry::should_propagate(data, dir) {
                continue;
            }
            let to = node_offset(from, dir);
            let Some(to_level) = self.level_in(Some(chunk), to) else {
                continue;
            };
            if max_new <= to_level {
                continue;
            }
            let to_state = state_in(Some(chunk), to);
            let tp = shape::light_props(to_state);
            let new_level = from_level - tp.opacity();
            if new_level <= to_level {
                continue;
            }
            if from_empty {
                if shape::shape_occludes_from_empty(to_state, tp, dir) {
                    continue;
                }
            } else {
                let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                    let st = state_in(Some(chunk), from);
                    (st, shape::light_props(st))
                });
                if shape::shape_occludes_with_props(fs, fp, to_state, tp, dir) {
                    continue;
                }
            }
            *slot = Some(IncHit { dir, to, new_level, to_empty: tp.is_empty_shape() });
        }
        for hit in hits.into_iter().flatten() {
            if !self.set_stored_level_in_chunk(chunk, hit.to, hit.new_level) {
                let sec = sec_of_block(hit.to);
                if let Some(slot) = self.deferred.get_mut(&sec) {
                    slot.set(
                        sec_rel(node_x(hit.to)) as usize,
                        sec_rel(node_y(hit.to)) as usize,
                        sec_rel(node_z(hit.to)) as usize,
                        hit.new_level as u8,
                    );
                }
                if self.track_dirty && self.track_affected {
                    let key = around_key(hit.to);
                    if self.last_around != Some(key) {
                        around_and_at_block_pos(hit.to, |s| {
                            self.affected.insert(s);
                        });
                        self.last_around = Some(key);
                    }
                }
            }
            if hit.new_level > 1 {
                self.enqueue_increase(hit.to, qentry::increase_skip(hit.new_level, hit.to_empty, hit.dir.opposite()));
            }
        }
    }

    /// Read phase of `propagateIncrease` (BlockLightEngine /
    /// SkyLightEngine): for every direction in `data`, decide whether
    /// light flows into the neighbour, *without writing anything*. The caller
    /// applies the hits in direction order, so writes/enqueues keep the exact
    /// sequence of the interleaved vanilla loop. That reordering is sound
    /// because a hit's write only touches its own neighbour node (distinct per
    /// direction) or, for sky, the column below it in sections the other
    /// directions' nodes never lie in, so no read depends on an earlier
    /// direction's write.
    ///
    /// `own` is the loaded chunk of `from` (looked up by the caller, who needs
    /// it for `from`'s own level too) and is shared by every in-chunk
    /// neighbour (all of up/down and most horizontal ones).
    #[inline]
    fn gather_increase<'w, W: LightChunkView + ?Sized>(
        &self,
        world: &'w W,
        own: Option<&'w Chunk>,
        from: i64,
        data: i64,
        from_level: i32,
    ) -> [Option<IncHit>; 6] {
        let mut hits = [None; 6];
        let own_pos = ChunkPos { x: node_x(from) >> 4, z: node_z(from) >> 4 };
        let from_empty = qentry::is_from_empty_shape(data);
        let mut from_state_props: Option<(BlockState, shape::LightProps)> = None;
        let max_new = from_level - 1;
        for (slot, dir) in hits.iter_mut().zip(DIRS) {
            if !qentry::should_propagate(data, dir) {
                continue;
            }
            let to = node_offset(from, dir);
            let to_pos = ChunkPos { x: node_x(to) >> 4, z: node_z(to) >> 4 };
            let to_chunk = if to_pos == own_pos { own } else { world.chunk(to_pos) };
            let Some(to_level) = self.level_in(to_chunk, to) else {
                continue;
            };
            if max_new <= to_level {
                continue;
            }
            let to_state = state_in(to_chunk, to);
            let tp = shape::light_props(to_state);
            let new_level = from_level - tp.opacity();
            if new_level <= to_level {
                continue;
            }
            if from_empty {
                if shape::shape_occludes_from_empty(to_state, tp, dir) {
                    continue;
                }
            } else {
                let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                    let st = state_in(own, from);
                    (st, shape::light_props(st))
                });
                if shape::shape_occludes_with_props(fs, fp, to_state, tp, dir) {
                    continue;
                }
            }
            *slot = Some(IncHit { dir, to, new_level, to_empty: tp.is_empty_shape() });
        }
        hits
    }

    /// Read phase of `propagateDecrease` (BlockLightEngine /
    /// SkyLightEngine), same contract as [`Self::gather_increase`].
    /// `with_emission` reads the zeroed neighbour's block state (block layer
    /// only; sky ignores it).
    #[inline]
    fn gather_decrease<W: LightChunkView + ?Sized>(
        &self,
        world: &W,
        from: i64,
        data: i64,
        with_emission: bool,
    ) -> [Option<DecHit>; 6] {
        let mut hits = [None; 6];
        let old_from_level = qentry::from_level(data);
        let own_pos = ChunkPos { x: node_x(from) >> 4, z: node_z(from) >> 4 };
        let own = world.chunk(own_pos);
        for (slot, dir) in hits.iter_mut().zip(DIRS) {
            if !qentry::should_propagate(data, dir) {
                continue;
            }
            let to = node_offset(from, dir);
            let to_pos = ChunkPos { x: node_x(to) >> 4, z: node_z(to) >> 4 };
            let to_chunk = if to_pos == own_pos { own } else { world.chunk(to_pos) };
            let Some(to_level) = self.level_in(to_chunk, to) else {
                continue;
            };
            if to_level == 0 {
                continue;
            }
            let zero = to_level <= old_from_level - 1;
            let (mut to_emission, mut to_empty) = (0, false);
            if zero && with_emission {
                let to_state = state_in(to_chunk, to);
                let tp = shape::light_props(to_state);
                let em = tp.emission() as i32;
                to_emission = if em > 0 && self.light_on_in_section(sec_of_block(to)) { em } else { 0 };
                to_empty = tp.is_empty_shape();
            }
            *slot = Some(DecHit { dir, to, to_level, zero, to_emission, to_empty });
        }
        hits
    }

    /// `BlockLightEngine.propagateIncrease` (BlockLightEngine).
    fn propagate_increase_block<W: LightWorld + ?Sized>(&mut self, world: &mut W, from: i64, data: i64, from_level: i32) {
        let own_pos = ChunkPos { x: node_x(from) >> 4, z: node_z(from) >> 4 };
        let own = world.chunk(own_pos);
        let hits = self.gather_increase(&*world, own, from, data, from_level);
        self.apply_increase_block(world, own_pos, hits);
    }

    /// Write phase of `propagateIncrease` for the block layer: hits in
    /// direction order.
    #[inline]
    fn apply_increase_block<W: LightWorld + ?Sized>(
        &mut self,
        world: &mut W,
        own_pos: ChunkPos,
        hits: [Option<IncHit>; 6],
    ) {
        let mut any = false;
        let mut any_cross = false;
        for h in hits.iter().flatten() {
            any = true;
            if (node_x(h.to) >> 4) != own_pos.x || (node_z(h.to) >> 4) != own_pos.z {
                any_cross = true;
            }
        }
        if !any {
            return;
        }
        if !any_cross && let Some(chunk) = world.chunk_mut(own_pos) {
            for hit in hits.into_iter().flatten() {
                if !self.set_stored_level_in_chunk(chunk, hit.to, hit.new_level) {
                    let sec = sec_of_block(hit.to);
                    if let Some(slot) = self.deferred.get_mut(&sec) {
                        slot.set(
                            sec_rel(node_x(hit.to)) as usize,
                            sec_rel(node_y(hit.to)) as usize,
                            sec_rel(node_z(hit.to)) as usize,
                            hit.new_level as u8,
                        );
                    }
                    if self.track_dirty && self.track_affected {
                        let key = around_key(hit.to);
                        if self.last_around != Some(key) {
                            around_and_at_block_pos(hit.to, |s| {
                                self.affected.insert(s);
                            });
                            self.last_around = Some(key);
                        }
                    }
                }
                if hit.new_level > 1 {
                    self.enqueue_increase(hit.to, qentry::increase_skip(hit.new_level, hit.to_empty, hit.dir.opposite()));
                }
            }
            return;
        }
        for hit in hits.into_iter().flatten() {
            self.set_stored_level(world, hit.to, hit.new_level);
            if hit.new_level > 1 {
                self.enqueue_increase(hit.to, qentry::increase_skip(hit.new_level, hit.to_empty, hit.dir.opposite()));
            }
        }
    }

    /// `BlockLightEngine.propagateDecrease` (BlockLightEngine).
    fn propagate_decrease_block<W: LightWorld + ?Sized>(&mut self, world: &mut W, from: i64, data: i64) {
        let x = node_x(from);
        let z = node_z(from);
        let lx = x & 15;
        let lz = z & 15;
        let own_pos = ChunkPos { x: x >> 4, z: z >> 4 };
        if lx > 0 && lx < 15 && lz > 0 && lz < 15
            && let Some(chunk) = world.chunk_mut(own_pos)
        {
            let old_from_level = qentry::from_level(data);
            let mut hits = [None; 6];
            for (slot, dir) in hits.iter_mut().zip(DIRS) {
                if !qentry::should_propagate(data, dir) {
                    continue;
                }
                let to = node_offset(from, dir);
                let Some(to_level) = self.level_in(Some(chunk), to) else {
                    continue;
                };
                if to_level == 0 {
                    continue;
                }
                let zero = to_level <= old_from_level - 1;
                let (mut to_emission, mut to_empty) = (0, false);
                if zero {
                    let to_state = state_in(Some(chunk), to);
                    let tp = shape::light_props(to_state);
                    let em = tp.emission() as i32;
                    to_emission = if em > 0 && self.light_on_in_section(sec_of_block(to)) { em } else { 0 };
                    to_empty = tp.is_empty_shape();
                }
                *slot = Some(DecHit { dir, to, to_level, zero, to_emission, to_empty });
            }
            for hit in hits.into_iter().flatten() {
                let (to, dir, to_level) = (hit.to, hit.dir, hit.to_level);
                if hit.zero {
                    if !self.set_stored_level_in_chunk(chunk, to, 0) {
                        let sec = sec_of_block(to);
                        if let Some(slot) = self.deferred.get_mut(&sec) {
                            slot.set(sec_rel(node_x(to)) as usize, sec_rel(node_y(to)) as usize, sec_rel(node_z(to)) as usize, 0);
                        }
                        if self.track_dirty && self.track_affected {
                            let key = around_key(to);
                            if self.last_around != Some(key) {
                                around_and_at_block_pos(to, |s| { self.affected.insert(s); });
                                self.last_around = Some(key);
                            }
                        }
                    }
                    if hit.to_emission < to_level {
                        self.enqueue_decrease(to, qentry::decrease_skip(to_level, dir.opposite()));
                    }
                    if hit.to_emission > 0 {
                        self.enqueue_increase(to, qentry::increase_emission(hit.to_emission, hit.to_empty));
                    }
                } else {
                    self.enqueue_increase(to, qentry::increase_only(to_level, false, dir.opposite()));
                }
            }
            return;
        }
        let hits = self.gather_decrease(&*world, from, data, true);
        for hit in hits.into_iter().flatten() {
            let (to, dir, to_level) = (hit.to, hit.dir, hit.to_level);
            if hit.zero {
                self.set_stored_level(world, to, 0);
                if hit.to_emission < to_level {
                    self.enqueue_decrease(to, qentry::decrease_skip(to_level, dir.opposite()));
                }
                if hit.to_emission > 0 {
                    self.enqueue_increase(to, qentry::increase_emission(hit.to_emission, hit.to_empty));
                }
            } else {
                self.enqueue_increase(to, qentry::increase_only(to_level, false, dir.opposite()));
            }
        }
    }

    /// `BlockLightEngine.propagateLightSources` (BlockLightEngine).
    fn propagate_sources_block<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos) {
        self.set_light_enabled_raw(zero_node_of(pos.x, pos.z), true);
        let Some(chunk) = world.chunk(pos) else { return };
        // `chunk.findBlockLightSources` (ChunkAccess): every block
        // with nonzero emission.
        let min_section = chunk.range.min_section();
        for (i, sec) in chunk.sections.iter().enumerate() {
            let Some(sec) = sec else { continue };
            // `findBlocks` → `section.maybeHas` (ChunkAccess): skip
            // the 4096-cell scan when no palette entry can emit.
            if !sec.maybe_has(|v| shape::light_props(BlockState(v)).emission() != 0) {
                continue;
            }
            let base_y = (min_section + i as i32) * 16;
            let base_x = pos.x << 4;
            let base_z = pos.z << 4;
            sec.states.for_each_value(|v, x, y, z| {
                let props = shape::light_props(BlockState(v));
                let emission = props.emission() as i32;
                if emission > 0 {
                    let node = block_node(base_x + x as i32, base_y + y as i32, base_z + z as i32);
                    self.enqueue_increase(node, qentry::increase_emission(emission, props.is_empty_shape()));
                }
            });
        }
    }

    // --- SkyLightEngine ------------------------------------------------------

    /// `getLowestSourceY(x, z, defaultValue)` (SkyLightEngine).
    fn lowest_source_y<W: LightWorld + ?Sized>(&mut self, world: &W, x: i32, z: i32, default: i32) -> i32 {
        let cx = block_to_sec(x);
        let cz = block_to_sec(z);
        match self.chunk(world, cx, cz) {
            Some(c) => SkyLightSources::lowest_source_y_in_chunk(c, sec_rel(x) as usize, sec_rel(z) as usize),
            None => default,
        }
    }

    /// `SkyLightEngine.checkNode` (SkyLightEngine).
    fn check_node_sky<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64) {
        let (x, y, z) = (node_x(node), node_y(node), node_z(node));
        let sec = sec_of_block(node);
        let lowest = if self.light_on_in_section(sec) {
            self.lowest_source_y(world, x, z, i32::MAX)
        } else {
            i32::MAX
        };
        if lowest != i32::MAX {
            self.update_sources_in_column(world, x, z, lowest);
        }
        if !self.storing(world, sec) {
            return;
        }
        if y >= lowest {
            self.enqueue_decrease(node, REMOVE_SKY_SOURCE);
            self.enqueue_increase(node, ADD_SKY_SOURCE);
        } else {
            let old = self.get_stored_level(world, node);
            if old > 0 {
                self.set_stored_level(world, node, 0);
                self.enqueue_decrease(node, qentry::decrease_all(old));
            } else {
                self.enqueue_decrease(node, PULL_LIGHT_IN);
            }
        }
    }

    /// `updateSourcesInColumn` (SkyLightEngine).
    fn update_sources_in_column<W: LightWorld + ?Sized>(&mut self, world: &mut W, x: i32, z: i32, lowest: i32) {
        let world_bottom = sec_to_block(self.current_lowest_y);
        self.remove_sources_below(world, x, z, lowest, world_bottom);
        self.add_sources_above(world, x, z, lowest, world_bottom);
    }

    /// `removeSourcesBelow` (SkyLightEngine).
    fn remove_sources_below<W: LightWorld + ?Sized>(&mut self, world: &mut W, x: i32, z: i32, lowest: i32, world_bottom: i32) {
        if lowest <= world_bottom {
            return;
        }
        let sx = block_to_sec(x);
        let sz = block_to_sec(z);
        let start_y = lowest - 1;
        let mut sy = block_to_sec(start_y);
        while self.has_data_at_or_below(sy) {
            if self.storing(world, sec_node(sx, sy, sz)) {
                let bottom = sec_to_block(sy);
                let top = bottom + 15;
                let mut y = top.min(start_y);
                loop {
                    if y < bottom {
                        break;
                    }
                    let node = block_node(x, y, z);
                    if self.get_stored_level(world, node) != 15 {
                        return;
                    }
                    self.set_stored_level(world, node, 0);
                    self.enqueue_decrease(
                        node,
                        if y == lowest - 1 { REMOVE_TOP_SKY_SOURCE } else { REMOVE_SKY_SOURCE },
                    );
                    y -= 1;
                }
            }
            sy -= 1;
        }
    }

    /// `addSourcesAbove` (SkyLightEngine).
    fn add_sources_above<W: LightWorld + ?Sized>(&mut self, world: &mut W, x: i32, z: i32, lowest: i32, world_bottom: i32) {
        let sx = block_to_sec(x);
        let sz = block_to_sec(z);
        let neighbor_lowest = self
            .lowest_source_y(world, x - 1, z, NEG_INF)
            .max(self.lowest_source_y(world, x + 1, z, NEG_INF))
            .max(self.lowest_source_y(world, x, z - 1, NEG_INF))
            .max(self.lowest_source_y(world, x, z + 1, NEG_INF));
        let start_y = lowest.max(world_bottom);
        let mut sec = sec_node(sx, block_to_sec(start_y), sz);
        while !self.is_above_data(sec) {
            if self.storing(world, sec) {
                let bottom = sec_to_block(sec_y(sec));
                let top = bottom + 15;
                let mut y = bottom.max(start_y);
                while y <= top {
                    let node = block_node(x, y, z);
                    if self.get_stored_level(world, node) == 15 {
                        return;
                    }
                    self.set_stored_level(world, node, 15);
                    if y < neighbor_lowest || y == lowest {
                        self.enqueue_increase(node, ADD_SKY_SOURCE);
                    }
                    y += 1;
                }
            }
            sec = sec_offset(sec, 0, 1, 0);
        }
    }

    /// `SkyLightEngine.propagateIncrease` (SkyLightEngine).
    fn propagate_increase_sky<W: LightWorld + ?Sized>(&mut self, world: &mut W, from: i64, data: i64, from_level: i32) {
        let empty_below = self.count_empty_sections_below_if_at_border(world, from);
        let own_pos = ChunkPos { x: node_x(from) >> 4, z: node_z(from) >> 4 };
        let own = world.chunk(own_pos);
        let hits = self.gather_increase(&*world, own, from, data, from_level);
        self.apply_increase_sky(world, own_pos, hits, empty_below);
    }

    /// Write phase of `propagateIncrease` for the sky layer.
    #[inline]
    fn apply_increase_sky<W: LightWorld + ?Sized>(
        &mut self,
        world: &mut W,
        own_pos: ChunkPos,
        hits: [Option<IncHit>; 6],
        empty_below: i32,
    ) {
        let mut any = false;
        let mut any_cross = false;
        for h in hits.iter().flatten() {
            any = true;
            if (node_x(h.to) >> 4) != own_pos.x || (node_z(h.to) >> 4) != own_pos.z {
                any_cross = true;
            }
        }
        if !any {
            return;
        }
        if !any_cross && empty_below == 0 && let Some(chunk) = world.chunk_mut(own_pos) {
            for hit in hits.into_iter().flatten() {
                if !self.set_stored_level_in_chunk(chunk, hit.to, hit.new_level) {
                    let sec = sec_of_block(hit.to);
                    if let Some(slot) = self.deferred.get_mut(&sec) {
                        slot.set(
                            sec_rel(node_x(hit.to)) as usize,
                            sec_rel(node_y(hit.to)) as usize,
                            sec_rel(node_z(hit.to)) as usize,
                            hit.new_level as u8,
                        );
                    }
                    if self.track_dirty && self.track_affected {
                        let key = around_key(hit.to);
                        if self.last_around != Some(key) {
                            around_and_at_block_pos(hit.to, |s| { self.affected.insert(s); });
                            self.last_around = Some(key);
                        }
                    }
                }
                if hit.new_level > 1 {
                    self.enqueue_increase(hit.to, qentry::increase_skip(hit.new_level, hit.to_empty, hit.dir.opposite()));
                }
            }
            return;
        }
        for hit in hits.into_iter().flatten() {
            self.set_stored_level(world, hit.to, hit.new_level);
            if hit.new_level > 1 {
                self.enqueue_increase(hit.to, qentry::increase_skip(hit.new_level, hit.to_empty, hit.dir.opposite()));
            }
            if empty_below != 0 {
                self.propagate_from_empty_sections(world, hit.to, hit.dir, hit.new_level, true, empty_below);
            }
        }
    }

    /// `SkyLightEngine.propagateDecrease` (SkyLightEngine).
    fn propagate_decrease_sky<W: LightWorld + ?Sized>(&mut self, world: &mut W, from: i64, data: i64) {
        let x = node_x(from);
        let z = node_z(from);
        let lx = x & 15;
        let lz = z & 15;
        let own_pos = ChunkPos { x: x >> 4, z: z >> 4 };
        if lx > 0 && lx < 15 && lz > 0 && lz < 15
            && let Some(chunk) = world.chunk_mut(own_pos)
        {
            // Interior XZ: `empty_below == 0` guaranteed and all 6 neighbours stay in `chunk`.
            let old_from_level = qentry::from_level(data);
            let mut hits = [None; 6];
            for (slot, dir) in hits.iter_mut().zip(DIRS) {
                if !qentry::should_propagate(data, dir) {
                    continue;
                }
                let to = node_offset(from, dir);
                let Some(to_level) = self.level_in(Some(chunk), to) else {
                    continue;
                };
                if to_level == 0 {
                    continue;
                }
                let zero = to_level <= old_from_level - 1;
                *slot = Some(DecHit { dir, to, to_level, zero, to_emission: 0, to_empty: false });
            }
            for hit in hits.into_iter().flatten() {
                let (to, dir, to_level) = (hit.to, hit.dir, hit.to_level);
                if hit.zero {
                    if !self.set_stored_level_in_chunk(chunk, to, 0) {
                        let sec = sec_of_block(to);
                        if let Some(slot) = self.deferred.get_mut(&sec) {
                            slot.set(sec_rel(node_x(to)) as usize, sec_rel(node_y(to)) as usize, sec_rel(node_z(to)) as usize, 0);
                        }
                        if self.track_dirty && self.track_affected {
                            let key = around_key(to);
                            if self.last_around != Some(key) {
                                around_and_at_block_pos(to, |s| { self.affected.insert(s); });
                                self.last_around = Some(key);
                            }
                        }
                    }
                    self.enqueue_decrease(to, qentry::decrease_skip(to_level, dir.opposite()));
                } else {
                    self.enqueue_increase(to, qentry::increase_only(to_level, false, dir.opposite()));
                }
            }
            return;
        }
        let empty_below = self.count_empty_sections_below_if_at_border(world, from);
        let hits = self.gather_decrease(&*world, from, data, false);
        for hit in hits.into_iter().flatten() {
            let (to, dir, to_level) = (hit.to, hit.dir, hit.to_level);
            if hit.zero {
                self.set_stored_level(world, to, 0);
                self.enqueue_decrease(to, qentry::decrease_skip(to_level, dir.opposite()));
                if empty_below != 0 {
                    self.propagate_from_empty_sections(world, to, dir, to_level, false, empty_below);
                }
            } else {
                self.enqueue_increase(to, qentry::increase_only(to_level, false, dir.opposite()));
            }
        }
    }

    /// `countEmptySectionsBelowIfAtBorder` (SkyLightEngine).
    fn count_empty_sections_below_if_at_border<W: LightWorld + ?Sized>(&self, world: &W, node: i64) -> i32 {
        let y = node_y(node);
        if sec_rel(y) != 0 {
            return 0;
        }
        let (x, z) = (node_x(node), node_z(node));
        let (lx, lz) = (sec_rel(x), sec_rel(z));
        if lx != 0 && lx != 15 && lz != 0 && lz != 15 {
            return 0;
        }
        let (sx, sy, sz) = (block_to_sec(x), block_to_sec(y), block_to_sec(z));
        let mut count = 0;
        while !self.storing(world, sec_node(sx, sy - count - 1, sz))
            && self.has_data_at_or_below(sy - count - 1)
        {
            count += 1;
        }
        count
    }

    /// `propagateFromEmptySections` (SkyLightEngine): when light
    /// enters a section-bottom block on a side edge, the columns below it
    /// made of empty (non-storing) sections inherit the level directly.
    fn propagate_from_empty_sections<W: LightWorld + ?Sized>(
        &mut self,
        world: &mut W,
        to: i64,
        dir: Dir,
        to_level: i32,
        increase: bool,
        empty_below: i32,
    ) {
        if empty_below == 0 {
            return;
        }
        let (x, z) = (node_x(to), node_z(to));
        if !crossed_section_edge(dir, sec_rel(x), sec_rel(z)) {
            return;
        }
        let y = node_y(to);
        let (sx, sz) = (block_to_sec(x), block_to_sec(z));
        let mut sy = block_to_sec(y) - 1;
        let bottom_sy = sy - empty_below + 1;
        while sy >= bottom_sy {
            let node = sec_node(sx, sy, sz);
            if !self.storing(world, node) {
                sy -= 1;
                continue;
            }
            let min_y = sec_to_block(sy);
            for local_y in (0..16).rev() {
                let bn = block_node(x, min_y + local_y, z);
                if increase {
                    self.set_stored_level(world, bn, to_level);
                    if to_level > 1 {
                        self.enqueue_increase(bn, qentry::increase_skip(to_level, true, dir.opposite()));
                    }
                } else {
                    self.set_stored_level(world, bn, 0);
                    self.enqueue_decrease(bn, qentry::decrease_skip(to_level, dir.opposite()));
                }
            }
            sy -= 1;
        }
    }

    /// `SkyLightEngine.setLightEnabled` (SkyLightEngine) — fill
    /// still-empty sky layers below `highestLowestSourceY - 1`.
    fn set_light_enabled_sky<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos, enable: bool, sky_top: Option<i32>) {
        self.set_light_enabled_raw(zero_node_of(pos.x, pos.z), enable);
        if !enable {
            return;
        }
        // Only the highest scalar is read below: take it straight off the
        // stored map instead of cloning the 512-byte map. The map is read
        // verbatim (vanilla `getHighestLowestSourceY`): an absent chunk, or
        // one whose `initializeLightSources` has not run yet, is
        // all-sentinel and its highest is `NEG_INF` whatever the level
        // range (`emptyChunkSources`) — filling it on demand here would
        // read sources vanilla has not computed yet. Callers going through
        // `initialize_chunk` fill the owning chunk first (see there).
        let highest = sky_top.unwrap_or_else(|| match world.chunk(pos) {
            Some(c) => c.sky_sources.highest_lowest_source_y(),
            None => NEG_INF,
        });
        // `highestNonSourceY = getHighestLowestSourceY() - 1`, then
        // `lowestFullySourceSectionY = blockToSectionCoord(highestNonSourceY) + 1`
        // and `bottom = max(bottomSectionY, lowestFullySourceSectionY)`
        // (SkyLightEngine). For the all-sentinel map
        // (`NEGATIVE_INFINITY` = i32::MIN, ChunkSkyLightSources)
        // Java's `MIN - 1` wraps to `MAX`, so `lowestFullySourceSectionY`
        // becomes `(MAX >> 4) + 1` and the `Math.max` makes the fill loop
        // empty: vanilla fills nothing for a fully sky-lit (or absent)
        // chunk. Rust debug builds panic on that subtraction instead of
        // wrapping, so skip the loop explicitly — the same outcome the
        // release wrap already produced.
        if highest == NEG_INF {
            return;
        }
        let lowest_full_sec = block_to_sec(highest - 1) + 1;
        let zero = zero_node_of(pos.x, pos.z);
        let top = self.top_sections.get(&zero).copied().unwrap_or(self.current_lowest_y);
        let bottom = self.current_lowest_y.max(lowest_full_sec);
        let mut sy = top - 1;
        while sy >= bottom {
            let node = sec_node(pos.x, sy, pos.z);
            let filled = self.with_layer_present_mut(world, node, |layer| {
                let empty = layer.is_empty();
                if empty {
                    layer.fill(15);
                }
                empty
            });
            if self.track_dirty && filled == Some(true) {
                self.mark_changed(node);
            }
            sy -= 1;
        }
    }

    /// `SkyLightEngine.propagateLightSources` (SkyLightEngine):
    /// seed 15s column-wise above `lowestSourceY`, enqueue boundary
    /// increases, stop at the first section with no source below it.
    fn propagate_sources_sky<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos) {
        self.set_light_enabled_raw(zero_node_of(pos.x, pos.z), true);
        let zero = zero_node_of(pos.x, pos.z);
        let top = self.top_sections.get(&zero).copied().unwrap_or(self.current_lowest_y);
        let bottom = self.current_lowest_y;
        let section_min_x = pos.x << 4;
        let section_min_z = pos.z << 4;

        // Snapshot only what seeding reads, without cloning the five
        // 512-byte source maps: own column values as a stack array, and per
        // neighbour just the border facing this chunk plus its
        // highest-lowest scalar. Every value comes from the same accessors
        // on the same stored map, read verbatim (vanilla
        // `propagateLightSources` reads each chunk's `ChunkSkyLightSources`
        // as-is): an absent chunk — or one whose `initializeLightSources`
        // has not run yet, i.e. an unpopulated map — contributes the
        // all-`NEG_INF` sentinel. Filling a neighbour's map on demand here
        // diverged from vanilla whenever a chunk lighted before its
        // neighbour reached `INITIALIZE_LIGHT` (border enqueues and the
        // `sources_below` break both read neighbour sources).
        let own_arr: [i32; 256] = match world.chunk(pos) {
            Some(c) => std::array::from_fn(|i| c.sky_sources.lowest_source_y(i & 15, i >> 4)),
            None => [NEG_INF; 256],
        };
        let neighbor = |world: &W, dx: i32, dz: i32, border: fn(usize) -> (usize, usize)| -> ([i32; 16], i32) {
            let snap = |s: &SkyLightSources| {
                let mut arr = [0i32; 16];
                for (i, v) in arr.iter_mut().enumerate() {
                    let (x, z) = border(i);
                    *v = s.lowest_source_y(x, z);
                }
                (arr, s.highest_lowest_source_y())
            };
            match world.chunk(ChunkPos { x: pos.x + dx, z: pos.z + dz }) {
                Some(c) => snap(&c.sky_sources),
                None => ([NEG_INF; 16], NEG_INF),
            }
        };
        let (north_arr, north_highest) = neighbor(world, 0, -1, |i| (i, 15));
        let (south_arr, south_highest) = neighbor(world, 0, 1, |i| (i, 0));
        let (west_arr, west_highest) = neighbor(world, -1, 0, |i| (15, i));
        let (east_arr, east_highest) = neighbor(world, 1, 0, |i| (0, i));
        // `highest_lowest_source_y` is `extend(max raw)`; max over the
        // already-extended column values is the same scalar (the sentinel
        // maps to `NEG_INF`, below every real value).
        let own_highest = own_arr.iter().copied().max().unwrap_or(NEG_INF);
        let any_neighbor_highest =
            north_highest.max(south_highest).max(west_highest).max(east_highest);
        let mut sy = top - 1;
        while sy >= bottom {
            let sec = sec_node(pos.x, sy, pos.z);
            if !self.storing(world, sec) {
                sy -= 1;
                continue;
            }
            let section_min_y = sec_to_block(sy);
            let section_max_y = section_min_y + 15;
            let mut sources_below = false;
            // Vanilla writes the seeded layer down from the section top for
            // every column reaching this section (`lowestSourceY <=
            // sectionMaxY`), even THROUGH opaque content: the `checkNode` /
            // decrease pass (`REMOVE_SKY_SOURCE` + pull-in) carves the shadow
            // back out on `run_updates`. This matches the vanilla order
            // (`propagateLightSources` seeds, the first `runLightUpdates`
            // fixes), and delivers horizontal sky under overhangs.


            // The destination layer is the same for all 256 columns of this
            // section: resolve it once (the loaded chunk's slot, else the
            // parked row — vanilla's global map) instead of re-hashing the
            // chunk map for every written block. `inc` is moved out of `self`
            // so the deferred-row borrow can live across the loops (the only
            // other thing the loop touches on `self` is `changed`).
            let mut inc = std::mem::take(&mut self.inc);
            let mut slot_in_chunk = true;
            let mut slot: Option<&mut LightData> = match chunk_slot_mut(world, self.layer, sec) {
                Some(s) if s.exists() => Some(s),
                _ => {
                    slot_in_chunk = false;
                    self.deferred.get_mut(&sec).filter(|s| s.exists())
                }
            };
            // `changed.insert(sec)` is idempotent: once per section.
            let mut changed_marked = false;
            if own_highest <= section_min_y {
                // O(1) full-sky section fast path (EM8): every column in this chunk has
                // `lowest_source_y <= section_min_y`, so all 4,096 blocks get level 15.
                // Share the static `[0xFF; 2048]` `Arc` under `track_dirty` to avoid a
                // 2 KiB heap allocation + memset per full-sky section while keeping
                // materialized `LightData::Data` variant and wire bytes bit-exact.
                if let Some(slot) = slot.as_deref_mut() {
                    if self.track_dirty {
                        let full = LightData::full_15_arc();
                        let already_full_data = match slot {
                            LightData::Data(d) => {
                                std::sync::Arc::ptr_eq(d, full) || d.iter().all(|&b| b == 0xFF)
                            }
                            _ => false,
                        };
                        if slot_in_chunk && !already_full_data {
                            self.changed.insert(sec);
                            self.changed_sections.insert(sec);
                            changed_marked = true;
                        }
                        if !already_full_data {
                            *slot = LightData::Data(std::sync::Arc::clone(full));
                        }
                    } else {
                        slot.fill(15);
                    }
                }
                if own_highest < section_min_y && any_neighbor_highest <= section_min_y {
                    // No own column ends at `section_min_y` and no neighbor column
                    // can shadow any border block in `[section_min_y, section_max_y]`.
                    sources_below = true;
                } else {
                    for z in 0..16usize {
                        let z_border = z == 0 || z == 15;
                        for x in 0..16usize {
                            let lowest = own_arr[z * 16 + x];
                            if lowest < section_min_y {
                                sources_below = true;
                            }
                            if !z_border && x != 0 && x != 15 {
                                if lowest == section_min_y {
                                    let node = block_node(
                                        section_min_x + x as i32,
                                        section_min_y,
                                        section_min_z + z as i32,
                                    );
                                    inc.push(node);
                                    inc.push(qentry::sky_source(true, false, false, false, false));
                                }
                                continue;
                            }
                            let n_low = if z == 0 { north_arr[x] } else { own_arr[(z - 1) * 16 + x] };
                            let s_low = if z == 15 { south_arr[x] } else { own_arr[(z + 1) * 16 + x] };
                            let w_low = if x == 0 { west_arr[z] } else { own_arr[z * 16 + x - 1] };
                            let e_low = if x == 15 { east_arr[z] } else { own_arr[z * 16 + x + 1] };
                            let neighbor_lowest = n_low.max(s_low).max(w_low).max(e_low);
                            if neighbor_lowest <= section_min_y && lowest < section_min_y {
                                continue;
                            }
                            let mut y = section_max_y.min(neighbor_lowest - 1).max(section_min_y);
                            while y >= section_min_y {
                                if y == lowest || y < neighbor_lowest {
                                    let node = block_node(section_min_x + x as i32, y, section_min_z + z as i32);
                                    inc.push(node);
                                    inc.push(qentry::sky_source(
                                        y == lowest,
                                        y < n_low,
                                        y < s_low,
                                        y < w_low,
                                        y < e_low,
                                    ));
                                }
                                y -= 1;
                            }
                        }
                    }
                }
            } else {
                for z in 0..16usize {
                    for x in 0..16usize {
                        let lowest = own_arr[z * 16 + x];
                        if lowest > section_max_y {
                            continue;
                        }
                        let n_low = if z == 0 { north_arr[x] } else { own_arr[(z - 1) * 16 + x] };
                        let s_low = if z == 15 { south_arr[x] } else { own_arr[(z + 1) * 16 + x] };
                        let w_low = if x == 0 { west_arr[z] } else { own_arr[z * 16 + x - 1] };
                        let e_low = if x == 15 { east_arr[z] } else { own_arr[z * 16 + x + 1] };
                        let neighbor_lowest = n_low.max(s_low).max(w_low).max(e_low);

                        let mut y = section_max_y;
                        while y >= section_min_y.max(lowest) {
                            // dataLayer.set — inside the existing layer.
                            if let Some(slot) = slot.as_deref_mut() {
                                if self.track_dirty
                                    && slot_in_chunk
                                    && !changed_marked
                                    && (!matches!(slot, LightData::Data(_)) || slot.get(x, (y & 15) as usize, z) != 15)
                                {
                                    self.changed.insert(sec);
                                    self.changed_sections.insert(sec);
                                    changed_marked = true;
                                }
                                slot.set(x, (y & 15) as usize, z, 15);
                            }
                            if y == lowest || y < neighbor_lowest {
                                let node = block_node(section_min_x + x as i32, y, section_min_z + z as i32);
                                // `enqueue_increase`, on the moved-out queue.
                                inc.push(node);
                                inc.push(qentry::sky_source(
                                    y == lowest,
                                    y < n_low,
                                    y < s_low,
                                    y < w_low,
                                    y < e_low,
                                ));
                            }
                            y -= 1;
                        }
                        if lowest < section_min_y {
                            sources_below = true;
                        }
                    }
                }
            }
            self.inc = inc;
            if changed_marked {
                self.last_changed = Some(sec);
            }
            // `getDataLayerToWrite` marks the section affected even without writes.
            self.with_layer_present_mut(world, sec, |_| {});
            if !sources_below {
                break;
            }
            sy -= 1;
        }
    }
}

/// `crossedSectionEdge` (SkyLightEngine): the propagation direction
/// crossed an x/z edge of the destination section.
pub(super) fn crossed_section_edge(dir: Dir, lx: i32, lz: i32) -> bool {
    match dir {
        Dir::North => lz == 15,
        Dir::South => lz == 0,
        Dir::West => lx == 15,
        Dir::East => lx == 0,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// LevelLightEngine (LevelLightEngine) — the public facade.
// ---------------------------------------------------------------------------

/// A section whose light changed during `run_updates`
/// (`sectionsAffectedByLightUpdates` → `onLightUpdate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyLightSection {
    /// Packed `SectionPos` node (`sec_node`).
    pub node: i64,
    pub layer: LightLayer,
}

/// `LevelLightEngine` — sky + block engines over the loaded world.
#[derive(Default)]
pub struct LevelLightEngine {
    sky: Option<LayerEngine>,
    block: Option<LayerEngine>,
    /// Shared per-column `sectionStates` (identical across sky and block layers).
    section_states: ColumnSectionStates,
}

impl LevelLightEngine {
    /// `new LevelLightEngine(chunkSource, hasBlockLight, hasSkyLight)`.
    pub fn new(has_block: bool, has_sky: bool) -> Self {
        Self {
            sky: has_sky.then(|| LayerEngine::new(LightLayer::Sky)),
            block: has_block.then(|| LayerEngine::new(LightLayer::Block)),
            section_states: ColumnSectionStates::default(),
        }
    }

    fn put_section_state<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64, state: i8) {
        let old = self.section_states.set(node, state);
        if state != 0 {
            if old == 0 {
                if let Some(e) = &mut self.block {
                    e.initialize_section(world, node);
                }
                if let Some(e) = &mut self.sky {
                    e.initialize_section(world, node);
                }
            }
        } else if old != 0 {
            if let Some(e) = &mut self.block {
                e.remove_section(node);
            }
            if let Some(e) = &mut self.sky {
                e.remove_section(node);
            }
        }
    }

    fn update_section_status_node<W: LightWorld + ?Sized>(&mut self, world: &mut W, node: i64, empty: bool) {
        if self.block.is_none() && self.sky.is_none() {
            return;
        }
        let state = self.section_states.get(node);
        let has_data = !empty;
        let new_state = if has_data { state | 32 } else { state & !32 };
        if state == new_state {
            return;
        }
        self.put_section_state(world, node, new_state);
        let inc: i8 = if empty { -1 } else { 1 };
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let n = sec_offset(node, dx, dy, dz);
                    let ns = self.section_states.get(n);
                    let count = (ns & 31) + inc;
                    debug_assert!((0..=26).contains(&count), "neighbor count {count} out of range");
                    let clamped = count.clamp(0, 26);
                    let new_ns = (ns & !31) | (clamped & 31);
                    if new_ns != ns {
                        self.put_section_state(world, n, new_ns);
                    }
                }
            }
        }
    }

    /// Enable or disable dirty-section tracking (`affected` / `changed` sets).
    /// Offline batch relighting (e.g. `/pregen`) never broadcasts light update
    /// packets and can set this to `false` to skip millions of hash-set inserts.
    pub fn set_track_dirty(&mut self, enabled: bool) {
        if let Some(e) = &mut self.sky {
            e.track_dirty = enabled;
        }
        if let Some(e) = &mut self.block {
            e.track_dirty = enabled;
        }
    }

    /// Enable or disable the 3×3×3 fan-out `affected` set independently of
    /// exact `changed` / `changed_sections` tracking. Live servers that drain
    /// `take_changed_light_sections` + `take_light_changed_chunks` can disable
    /// `affected` to avoid up to ~1,300 hash-set inserts per chunk install.
    pub fn set_track_affected(&mut self, enabled: bool) {
        if let Some(e) = &mut self.sky {
            e.track_affected = enabled;
        }
        if let Some(e) = &mut self.block {
            e.track_affected = enabled;
        }
    }

    /// `hasLightWork`.
    pub fn has_light_work(&self) -> bool {
        self.sky.as_ref().is_some_and(LayerEngine::has_light_work)
            || self.block.as_ref().is_some_and(LayerEngine::has_light_work)
    }

    /// `skyEngine != null` (`LevelLightEngine`) — `false` in a
    /// dimension whose type has `hasSkyLight` false (`ChunkMap`,
    /// the Nether): no sky work, and light packets carry no sky bits
    /// (`prepareSectionData` reads the dummy listener).
    pub fn has_sky(&self) -> bool {
        self.sky.is_some()
    }

    /// `checkBlock(pos)` — queue a node re-check for both engines.
    /// `Chunk::set_block` callers should go through [`Self::on_block_change`]
    /// which also maintains `ChunkSkyLightSources`.
    pub fn check_block(&mut self, pos: BlockPos) {
        let node = block_node(pos.x, pos.y, pos.z);
        if let Some(e) = &mut self.block {
            e.nodes.add(node);
        }
        if let Some(e) = &mut self.sky {
            e.nodes.add(node);
        }
    }

    /// The block-write hook (LevelChunk + ProtoChunk):
    /// when `hasDifferentLightProperties` holds, maintain the chunk's sky
    /// sources then queue `checkBlock`. `update_section_status` is the
    /// caller's job (`wasEmpty != isEmpty`).
    pub fn on_block_change<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: BlockPos, old: BlockState, new: BlockState) {
        if !shape::has_different_light_properties(old, new) {
            return;
        }
        if self.sky.is_some() {
            let pos_c = ChunkPos { x: pos.x >> 4, z: pos.z >> 4 };
            if let Some(chunk) = world.chunk_mut(pos_c) {
                chunk.ensure_sky_sources();
                // In-place update: the `get` closure borrows only the
                // sections/range fields (disjoint from `sky_sources`), so
                // `self` stays borrowable — no `mem::take` of a 512-byte
                // map per write. `get(x, y, z)` takes column-local x/z.
                let sections = &chunk.sections;
                let min_y = chunk.range.min_y;
                let n_sections = chunk.range.section_count();
                chunk.sky_sources.update(
                    (pos.x & 15) as usize,
                    pos.y,
                    (pos.z & 15) as usize,
                    &mut move |x, y, z| {
                        if y < min_y {
                            return BlockState::AIR;
                        }
                        let i = ((y - min_y) >> 4) as usize;
                        if i >= n_sections {
                            return BlockState::AIR;
                        }
                        sections[i]
                            .as_ref()
                            .map(|s| s.get_block(x as usize & 15, y as usize & 15, z as usize & 15))
                            .unwrap_or(BlockState::AIR)
                    },
                );
            }
        }
        self.check_block(pos);
    }

    /// `updateSectionStatus(pos, sectionEmpty)` for a *block position*
    /// (LevelChunk) — resolves the section containing `pos`.
    pub fn update_section_status<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: BlockPos, section_empty: bool) {
        let node = sec_of_block(block_node(pos.x, pos.y, pos.z));
        self.update_section_status_node(world, node, section_empty);
    }

    /// Chunk light initialization (`ThreadedLevelLightEngine.initializeLight`
    /// + `lightChunk`, collapsed for the tick thread):
    ///
    /// 1. Pull in `deferred` layers created by neighbor bookkeeping while
    ///    this chunk was absent; `retainData(pos, lighted)` for stored
    ///    chunks (parsed NBT layers already live in `chunk.light`, which is
    ///    the map row — no queue round-trip needed).
    /// 2. `updateSectionStatus` for every non-all-air content section —
    ///    the neighbor-bump creates layers in the 26-neighborhood,
    ///    including already-loaded neighbor chunks (vanilla's cross-chunk
    ///    path, free in its global `DataLayerStorageMap`).
    /// 3. `setLightEnabled(pos, has_stored_light)` + `retainData(pos,false)`.
    /// 4. When there is no stored light (`lighted == false`),
    ///    `propagateLightSources`: sky seeds from `ChunkSkyLightSources`
    ///    (already `fill_from`'d on the chunk) + block emitter scan
    ///    (`findBlockLightSources`, palette-gated via `maybeHas`).
    ///
    /// The caller finishes with [`Self::run_updates`].
    pub fn initialize_chunk<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos, has_stored_light: bool) {
        self.initialize_chunk_with_sky_top(world, pos, has_stored_light, None);
    }

    /// Region workers may already have scanned a stored chunk. The hint is
    /// valid only for the unchanged blocks of that load; propagation and
    /// adoption of all neighbour layers still run here, in their usual order.
    pub fn initialize_chunk_with_sky_top<W: LightWorld + ?Sized>(
        &mut self, world: &mut W, pos: ChunkPos, has_stored_light: bool, sky_top: Option<i32>,
    ) {
        // `LevelLightEngine` without a sky engine (ChunkMap —
        // `dimensionType().hasSkyLight()` false, the Nether) queues nothing
        // for SKY: `queueSectionData` hits the null `skyEngine`, so a parsed
        // `SkyLight` NBT row is dropped, and `getLayerListener(SKY)` is the
        // dummy listener (`LevelLightEngine`) that reports no
        // data — packets carry no sky bits. Our parsed rows already sit in
        // `chunk.light`, so they are cleared here to the same effect.
        if self.sky.is_none()
            && let Some(chunk) = world.chunk_mut(pos)
        {
            for light in chunk.light.iter_mut() {
                light.sky = LightData::Absent;
            }
        }
        // `retainData` (SerializableChunkData) + deferred
        // adoption. Vanilla queues NBT `SkyLight`/`BlockLight` arrays into
        // `queuedSections` without touching `updatingSectionData`; here the
        // parsed layers already live in `chunk.light`, which IS the map row
        // — so nothing needs staging: `initialize_section` skips populated
        // slots (`!storing`) and `sweep_removed`'s adoption replaces
        // engine-created layers with queued data where queued exists.
        // What we do pull in is `deferred` — layers created by neighbor
        // bookkeeping while this chunk was absent — into still-empty slots
        // (an existing `cur` is always the authoritative row: NBT-parsed
        // data for stored chunks, or an already-flooded bump layer).
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            let Some(e) = e else { continue };
            let zero = zero_node_of(pos.x, pos.z);
            if has_stored_light {
                e.retained.insert(zero);
            }
            let Some(chunk) = world.chunk_mut(pos) else { continue };
            let range = chunk.range;
            for i in 0..range.light_sections() {
                let sy = range.min_light_section() + i as i32;
                let node = sec_node(pos.x, sy, pos.z);
                let light = &mut chunk.light[i];
                let cur = match layer {
                    LightLayer::Sky => &mut light.sky,
                    LightLayer::Block => &mut light.block,
                };
                if !cur.exists() {
                    if let Some(d) = e.deferred.remove(&node) {
                        *cur = d;
                    }
                }
            }
        }

        // initializeLight PRE_UPDATE (ThreadedLevelLightEngine):
        // `updateSectionStatus` for every non-all-air content section. The
        // neighbor-bump inside `update_section_status` is what creates light
        // layers in the 26-neighborhood — including border sections and
        // already-loaded neighbor chunks (the cross-chunk path vanilla gets
        // "for free" from its global `DataLayerStorageMap`). All-air
        // sections are skipped exactly like vanilla (`sectionEmpty` is never
        // sent for absent sections; absent == empty already) — init cost is
        // proportional to content sections + emitters + sky-source edges,
        // not to block count.
        let count = world
            .chunk(pos)
            .map(|c| c.range.section_count())
            .unwrap_or(crate::chunk::SECTIONS);
        let min_section = world
            .chunk(pos)
            .map(|c| c.range.min_section())
            .unwrap_or(crate::chunk::MIN_SECTION);
        for i in 0..count {
            let sy = min_section + i as i32;
            let non_empty = world
                .chunk(pos)
                .and_then(|c| c.sections[i].as_ref())
                .is_some_and(|s| !s.has_only_air());
            if !non_empty {
                continue;
            }
            let node = sec_node(pos.x, sy, pos.z);
            self.update_section_status_node(world, node, false);
        }
        // `initializeLightSources` (ChunkStatusTasks.initializeLight) runs
        // before vanilla's PRE/POST light tasks: fill the OWNING chunk's
        // source map here so the POST `setLightEnabled` fill reads real
        // values (the sky reads above now take maps verbatim instead of
        // filling on demand). Neighbour maps are deliberately NOT filled —
        // vanilla reads those verbatim, sentinel until that chunk's own
        // `initializeLightSources`. A caller-supplied `sky_top` hint
        // already carries the filled highest scalar, so skip the fill then.
        if sky_top.is_none()
            && let Some(c) = world.chunk_mut(pos)
        {
            c.ensure_sky_sources();
        }
        // POST_UPDATE: setLightEnabled + retainData(false). Vanilla runs
        // both AFTER the next `runLightUpdates` — `set_light_enabled`
        // triggers one itself when it seeds — so the unretain is deferred
        // to the end of the next `run_updates` (kept in `retained` while
        // that run's `markNewInconsistencies` sweeps, exactly like
        // vanilla's `retainData(false)` arriving after the sweep).
        self.enable_with_sky_top(world, pos, has_stored_light, sky_top);
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            if let Some(e) = e {
                e.pending_unretain.insert(zero_node_of(pos.x, pos.z));
            }
        }

        // lightChunk task: propagateLightSources when not already lit.
        if !has_stored_light {
            if self.sky.is_some()
                && let Some(c) = world.chunk_mut(pos)
            {
                c.ensure_sky_sources();
            }
            if let Some(e) = &mut self.block {
                e.propagate_sources_block(world, pos);
            }
            if let Some(e) = &mut self.sky {
                e.propagate_sources_sky(world, pos);
            }
        }
    }

    /// `setLightEnabled(pos, enable)` on both engines
    /// (LevelLightEngine); the sky override fills empty layers
    /// (SkyLightEngine).
    pub fn set_light_enabled<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos, enable: bool) {
        // Direct callers (snapshot baking) have no `initializeLightSources`
        // step: fill the owning chunk's map so the enable fill reads real
        // sources. No-op when already populated (the parity probe fills
        // its owning chunk at `init`, like the oracle).
        if enable
            && let Some(c) = world.chunk_mut(pos)
        {
            c.ensure_sky_sources();
        }
        self.enable_with_sky_top(world, pos, enable, None);
    }

    fn enable_with_sky_top<W: LightWorld + ?Sized>(
        &mut self, world: &mut W, pos: ChunkPos, enable: bool, sky_top: Option<i32>,
    ) {
        if let Some(e) = &mut self.block {
            e.set_light_enabled_raw(zero_node_of(pos.x, pos.z), enable);
        }
        if let Some(e) = &mut self.sky {
            e.set_light_enabled_sky(world, pos, enable, sky_top);
        }
    }
    /// `retainData(pos, retain)` (LayerLightSectionStorage +
    /// SerializableChunkData): `retain=true` marks the column so
    /// a removed layer is kept in `queued` instead of dropped; `retain=false`
    /// is vanilla's POST_UPDATE task, so it lands in `pending_unretain` and
    /// runs at the end of the next `run_updates`.
    pub fn retain_data(&mut self, pos: ChunkPos, retain: bool) {
        let zero = zero_node_of(pos.x, pos.z);
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            let Some(e) = e else { continue };
            if retain {
                e.retained.insert(zero);
            } else {
                e.pending_unretain.insert(zero);
            }
        }
    }

    /// `queueSectionData(layer, sectionPos, data)`
    /// (LayerLightSectionStorage): stage a stored layer for
    /// adoption by `sweep_removed`; `None` drops the staged row without
    /// marking inconsistencies (vanilla `null` → `queuedSections.remove`).
    pub fn queue_section_data(&mut self, layer: LightLayer, node: i64, data: Option<LightData>) {
        let e = match layer {
            LightLayer::Sky => self.sky.as_mut(),
            LightLayer::Block => self.block.as_mut(),
        };
        let Some(e) = e else { return };
        match data {
            Some(d) => {
                e.queued.insert(node, d);
            }
            None => {
                e.queued.remove(&node);
            }
        }
    }

    /// `getDataLayerData(sectionNode)` (LayerLightSectionStorage):
    /// the layer a light packet would send for the section — the queued row
    /// first, then the stored layer — or `None` when the section holds no
    /// data. Deferred rows of absent chunks are consulted too (their
    /// sections would be adopted on load).
    pub fn data_layer_data<'a, W: LightWorld + ?Sized>(&'a self, world: &'a W, layer: LightLayer, node: i64) -> Option<&'a LightData> {
        let e = match layer {
            LightLayer::Sky => self.sky.as_ref(),
            LightLayer::Block => self.block.as_ref(),
        }?;
        if let Some(q) = e.queued.get(&node) {
            return Some(q);
        }
        e.stored_layer(world, node)
    }

    /// Chunk unload (`updateChunkStatus(pos, true)`,
    /// ThreadedLevelLightEngine): un-retain, disable, drop queued
    /// data for every light section, mark all content sections empty — then
    /// move the chunk's remaining light layers into `deferred`. Vanilla's
    /// `updateChunkStatus` never touches `updatingSectionData`: the global
    /// map keeps every stored layer, and `markNewInconsistencies` later drops
    /// only the rows whose state reached 0 (a retained column re-queues
    /// them instead). Layers in `deferred` reproduce exactly that: state>0
    /// sections keep their data (and a border section of a still-loaded
    /// neighbor chunk keeps the light the neighbor built), state-0 rows are
    /// swept by `remove_layer`, and `initialize_chunk` adopts them back if
    /// the chunk reloads before the sweep.
    /// The drain runs last so `set_layer` writes the status bumps created
    /// still land in the chunk (mirroring the global map write) and are
    /// carried out with it.
    pub fn unload_chunk<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos) {
        let zero = zero_node_of(pos.x, pos.z);
        let (min_light_section, light_sections, min_section, section_count) = world
            .chunk(pos)
            .map(|c| {
                let r = c.range;
                (r.min_light_section(), r.light_sections(), r.min_section(), r.section_count())
            })
            .unwrap_or((
                crate::chunk::MIN_LIGHT_SECTION,
                crate::chunk::LIGHT_SECTIONS,
                crate::chunk::MIN_SECTION,
                crate::chunk::SECTIONS,
            ));
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            let Some(e) = e else { continue };
            e.retained.remove(&zero);
            e.set_light_enabled_raw(zero, false);
            // A `retainData(false)` scheduled by a chunk that loaded and
            // unloaded inside one run never ran — drop it with the retain.
            e.pending_unretain.remove(&zero);
            for i in 0..light_sections {
                let sy = min_light_section + i as i32;
                e.queued.remove(&sec_node(pos.x, sy, pos.z));
            }
        }
        for i in 0..section_count {
            let sy = min_section + i as i32;
            self.update_section_status_node(world, sec_node(pos.x, sy, pos.z), true);
        }
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            let Some(e) = e else { continue };
            // Drain the chunk's remaining layers into `deferred` — the
            // global-map rows vanilla keeps (LayerLightSectionStorage:
            // 25-26: `updatingSectionData` is not per-chunk). Every existing
            // row moves, not only state>0 ones: `sweep_removed`'s
            // `remove_layer` already handles `to_remove` nodes (drop, or
            // re-queue when the column is retained), and a kept row must be
            // the chunk's authoritative layer, so an older `deferred` row
            // for the same node is overwritten.
            if let Some(chunk) = world.chunk_mut(pos) {
                for i in 0..light_sections {
                    let light = &mut chunk.light[i];
                    let slot = match layer {
                        LightLayer::Sky => &mut light.sky,
                        LightLayer::Block => &mut light.block,
                    };
                    if slot.exists() {
                        let sy = min_light_section + i as i32;
                        e.deferred.insert(sec_node(pos.x, sy, pos.z), std::mem::take(slot));
                    }
                }
            }
        }
    }

    /// `propagateLightSources` on both engines (LevelLightEngine).
    pub fn propagate_light_sources<W: LightWorld + ?Sized>(&mut self, world: &mut W, pos: ChunkPos) {
        // Owning chunk only: the `initializeLightSources`-equivalent fill
        // for direct callers. Neighbour maps stay verbatim (sentinel until
        // their own init), matching vanilla's reads inside
        // `SkyLightEngine.propagateLightSources`.
        if let Some(c) = world.chunk_mut(pos) {
            c.ensure_sky_sources();
        }
        if let Some(e) = &mut self.block {
            e.propagate_sources_block(world, pos);
        }
        if let Some(e) = &mut self.sky {
            e.propagate_sources_sky(world, pos);
        }
    }

    /// `runLightUpdates` (LevelLightEngine) — block engine first.
    pub fn run_updates<W: LightWorld + ?Sized>(&mut self, world: &mut W) -> usize {
        let mut count = 0;
        if let Some(e) = &mut self.block {
            count += e.run_updates(world);
        }
        if let Some(e) = &mut self.sky {
            count += e.run_updates(world);
        }
        count
    }

    /// Per-layer counters of the last `run_updates` — profiling only.
    /// `(block engine, sky engine)`; `None` when that engine is disabled.
    pub fn last_update_stats(&self) -> (Option<UpdateStats>, Option<UpdateStats>) {
        (
            self.block.as_ref().map(|e| e.stats),
            self.sky.as_ref().map(|e| e.stats),
        )
    }
    /// Drain `sectionsAffectedByLightUpdates` for both layers — the server
    /// turns these into `clientbound:light_update` packets
    /// (`LightChunkGetter.onLightUpdate`).
    pub fn take_dirty_light_sections(&mut self) -> Vec<DirtyLightSection> {
        let mut out = Vec::new();
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            if let Some(e) = e {
                e.last_around = None;
                out.extend(e.affected.drain().map(|node| DirtyLightSection { node, layer }));
            }
        }
        out
    }

    /// Clear `affected` without allocating when the caller uses
    /// [`Self::take_changed_light_sections`] instead of
    /// [`Self::take_dirty_light_sections`].
    pub fn clear_dirty_light_sections(&mut self) {
        for e in [self.sky.as_mut(), self.block.as_mut()].into_iter().flatten() {
            e.last_around = None;
            e.affected.clear();
        }
    }

    /// Drain only the sections whose stored light data in a loaded chunk
    /// actually changed (created, replaced, removed, or value-modified) since
    /// the last call. Unlike [`Self::take_dirty_light_sections`], this omits
    /// unchanged 3×3×3 / 1-block neighbor fan-out entries so server
    /// `ClientboundLightUpdatePacket` broadcasts never send no-op layers.
    pub fn take_changed_light_sections(&mut self) -> Vec<DirtyLightSection> {
        let mut out = Vec::new();
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let e = match layer {
                LightLayer::Sky => &mut self.sky,
                LightLayer::Block => &mut self.block,
            };
            if let Some(e) = e {
                e.last_changed = None;
                out.extend(e.changed_sections.drain().map(|node| DirtyLightSection { node, layer }));
            }
        }
        out
    }

    /// Drain the chunks whose stored light data actually changed (see
    /// `LayerEngine::changed`), deduplicated. Vanilla builds the chunk packet
    /// per send, so it needs no such set; this port caches the framed packet
    /// and must drop it exactly when the light bytes it holds went stale.
    pub fn take_light_changed_chunks(&mut self) -> Vec<ChunkPos> {
        let mut out: Vec<ChunkPos> = Vec::new();
        for e in [self.sky.as_mut(), self.block.as_mut()].into_iter().flatten() {
            e.last_changed = None;
            out.extend(e.changed.drain().map(|node| ChunkPos { x: sec_x(node), z: sec_z(node) }));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// `getLightValue(layer, pos)` — block light of a block position
    /// (`BlockLightSectionStorage.getLightValue`, `BlockLightSectionStorage`):
    /// absent layer → 0.
    pub fn block_light_at<W: LightChunkView + ?Sized>(&self, world: &W, pos: BlockPos) -> i32 {
        let Some(e) = &self.block else { return 0 };
        let node = block_node(pos.x, pos.y, pos.z);
        let sec = sec_of_block(node);
        let l = e.stored_layer(world, sec);
        match l {
            Some(l) if l.exists() => {
                l.get(sec_rel(pos.x) as usize, sec_rel(pos.y) as usize, sec_rel(pos.z) as usize) as i32
            }
            _ => 0,
        }
    }

    /// `SkyLightSectionStorage.getLightValue` (SkyLightSectionStorage):
    /// a present layer reads at the true position; absent layers read the
    /// bottom row (`getFlatIndex`, y &= ~15) of the first layer above, or 15
    /// when above all data.
    pub fn sky_light_at<W: LightChunkView + ?Sized>(&self, world: &W, pos: BlockPos) -> i32 {
        let Some(e) = &self.sky else { return 0 };
        let node = block_node(pos.x, pos.y, pos.z);
        let mut sec = sec_of_block(node);
        let mut sy = sec_y(sec);
        let top = e.top_section_of(sec);
        if top == e.current_lowest_y || sy >= top {
            return 15;
        }
        // Present layer at the query section: true local coords.
        let l = e.stored_layer(world, sec);
        if let Some(l) = l {
            if l.exists() {
                return l.get(
                    sec_rel(pos.x) as usize,
                    sec_rel(pos.y) as usize,
                    sec_rel(pos.z) as usize,
                ) as i32;
            }
        }
        // Absent: flatten to the section's bottom row before walking up
        // (BlockPos.getFlatIndex — y &= ~15) so every layer above is sampled
        // at its own base row.
        let flat = block_node(pos.x, pos.y & !15, pos.z);
        loop {
            sy += 1;
            if sy >= top {
                return 15;
            }
            sec = sec_offset(sec, 0, 1, 0);
            let l = e.stored_layer(world, sec);
            if let Some(l) = l {
                if l.exists() {
                    return l.get(
                        sec_rel(node_x(flat)) as usize,
                        sec_rel(node_y(flat)) as usize,
                        sec_rel(node_z(flat)) as usize,
                    ) as i32;
                }
            }
        }
    }
}

#[cfg(test)]
mod held_chunk_tests {
    use std::collections::HashMap;

    use mc_data::block::{Block, BlockState};
    use mc_data::math::{BlockPos, ChunkPos};

    use crate::chunk::{Chunk, HeightRange};
    use crate::light::SkyLightSources;

    use super::{LevelLightEngine, LightWorld};

    struct World {
        chunks: HashMap<(i32, i32), Chunk>,
    }

    impl World {
        fn state(name: &str) -> BlockState {
            Block::from_name(name).unwrap().default_state()
        }

        fn put(&mut self, pos: BlockPos, state: BlockState) {
            let c = self.chunks.get_mut(&(pos.x >> 4, pos.z >> 4)).expect("test chunk");
            c.set_block(pos, state);
            c.invalidate_cache();
        }
    }

    impl LightWorld for World {
        fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
            self.chunks.get(&(pos.x, pos.z))
        }

        fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
            self.chunks.get_mut(&(pos.x, pos.z))
        }
    }

    fn settle(w: &mut World, engine: &mut LevelLightEngine) {
        for _ in 0..16 {
            if engine.run_updates(w) == 0 {
                break;
            }
        }
        for c in w.chunks.values_mut() {
            c.invalidate_cache();
        }
    }

    /// The increase fast path holds one chunk's `&mut` across consecutive
    /// queue entries; it must drop/replace it when the queue crosses into
    /// another chunk or takes the general (border) path, never serving a
    /// stale chunk. Torch falloff in air is 14 - Manhattan distance, so
    /// the second torch (in chunk 1) must also re-light chunk 0's border
    /// column on the way back.
    #[test]
    fn held_chunk_switches_chunks_and_back_exactly() {
        let mut w = World { chunks: HashMap::new() };
        for cx in [0, 1] {
            w.chunks.insert(
                (cx, 0),
                Chunk::new(ChunkPos { x: cx, z: 0 }, HeightRange::OVERWORLD),
            );
        }
        let torch = World::state("minecraft:torch");
        w.put(BlockPos { x: 8, y: 64, z: 8 }, torch);
        for c in w.chunks.values_mut() {
            c.prime_heightmaps();
            let sources = SkyLightSources::fill_from_new(c);
            c.sky_sources = sources;
        }
        let mut engine = LevelLightEngine::new(true, true);
        for cx in [0, 1] {
            engine.initialize_chunk(&mut w, ChunkPos { x: cx, z: 0 }, false);
        }
        settle(&mut w, &mut engine);

        let at = |w: &World, engine: &LevelLightEngine, x: i32| {
            engine.block_light_at(w, BlockPos { x, y: 64, z: 8 })
        };
        assert_eq!(at(&w, &engine, 8), 14);
        assert_eq!(at(&w, &engine, 15), 7);
        assert_eq!(at(&w, &engine, 16), 6, "border column in chunk 1");
        assert_eq!(at(&w, &engine, 17), 5);

        // Second torch in chunk 1: switching back to chunk 0 must come
        // through fresh lookups, so (15, 64, 8) rises to 14 - 5 = 9.
        let pos = BlockPos { x: 20, y: 64, z: 8 };
        let c = w.chunks.get_mut(&(1, 0)).unwrap();
        let idx = c.section_index(pos.y).unwrap();
        let was_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        let old = c.set_block(pos, torch).unwrap_or(BlockState::AIR);
        let is_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        if was_empty != is_empty {
            engine.update_section_status(&mut w, pos, is_empty);
        }
        engine.on_block_change(&mut w, pos, old, torch);
        settle(&mut w, &mut engine);

        assert_eq!(at(&w, &engine, 20), 14);
        assert_eq!(at(&w, &engine, 16), 10);
        assert_eq!(at(&w, &engine, 15), 9, "chunk 0 re-lit after chunk 1 entries");
        assert_eq!(at(&w, &engine, 8), 14);
    }
}
