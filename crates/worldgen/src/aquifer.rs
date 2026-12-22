//! `Aquifer` (`Aquifer`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mc_data::block::{Block, BlockState};
use mc_random::PositionalRandomFactory;
use rustc_hash::FxHashMap;

use crate::density::FunctionContext;
use crate::mth;


/// `Blocks.WATER`/`Blocks.LAVA` default states, resolved once: the registry's
/// name lookup is a binary search, and `FluidPicker::new` runs in hot paths
/// (once per `NoiseChunk` and once per `iterateNoiseColumn` query).
static WATER_STATE: std::sync::LazyLock<BlockState> = std::sync::LazyLock::new(|| {
    Block::from_name("minecraft:water").unwrap().default_state()
});
static LAVA_STATE: std::sync::LazyLock<BlockState> = std::sync::LazyLock::new(|| {
    Block::from_name("minecraft:lava").unwrap().default_state()
});
/// `DimensionType.WAY_BELOW_MIN_Y` (`DimensionType`). MIN_Y = -2032.
pub const WAY_BELOW_MIN_Y: i32 = -2032 << 4;
/// `DimensionType.MIN_Y`.
pub const DIMENSION_MIN_Y: i32 = -2032;

const X_RANGE: i32 = 10;
const Y_RANGE: i32 = 9;
const Z_RANGE: i32 = 10;
#[allow(dead_code)]
const X_SPACING: i32 = 16;
#[allow(dead_code)]
const Y_SPACING: i32 = 12;
#[allow(dead_code)]
const Z_SPACING: i32 = 16;
const SAMPLE_OFFSET_X: i32 = -5;
const SAMPLE_OFFSET_Y: i32 = 1;
const SAMPLE_OFFSET_Z: i32 = -5;
#[allow(dead_code)]
const FLOWING_UPDATE_SIMULARITY: f64 = {
    // similarity(square(10), square(12)) — `Aquifer`
    1.0 - (144.0 - 100.0) / 25.0
};

/// `Aquifer.SURFACE_SAMPLING_OFFSETS_IN_CHUNKS` (`Aquifer`).
const SURFACE_SAMPLING_OFFSETS: [[i32; 2]; 13] = [
    [0, 0],
    [-2, -1],
    [-1, -1],
    [0, -1],
    [1, -1],
    [-3, 0],
    [-2, 0],
    [-1, 0],
    [1, 0],
    [-2, 1],
    [-1, 1],
    [0, 1],
    [1, 1],
];

/// Packed `BlockPos.asLong` (`BlockPos`).
const PACKED_H: u32 = 26;
const PACKED_Y: u32 = 12;
const X_OFF: u32 = 38;
const Z_OFF: u32 = 12;

#[inline]
pub fn block_pos_as_long(x: i32, y: i32, z: i32) -> i64 {
    let x_mask = (1i64 << PACKED_H) - 1;
    let y_mask = (1i64 << PACKED_Y) - 1;
    let z_mask = (1i64 << PACKED_H) - 1;
    ((x as i64) & x_mask) << X_OFF | ((y as i64) & y_mask) | ((z as i64) & z_mask) << Z_OFF
}

#[inline]
pub fn block_pos_x(p: i64) -> i32 {
    p.wrapping_shl(64 - X_OFF - PACKED_H)
        .wrapping_shr(64 - PACKED_H) as i32
}

#[inline]
pub fn block_pos_y(p: i64) -> i32 {
    p.wrapping_shl(64 - PACKED_Y).wrapping_shr(64 - PACKED_Y) as i32
}

#[inline]
pub fn block_pos_z(p: i64) -> i32 {
    p.wrapping_shl(64 - Z_OFF - PACKED_H)
        .wrapping_shr(64 - PACKED_H) as i32
}

#[inline]
fn grid_x(block: i32) -> i32 {
    block >> 4
}
#[inline]
fn grid_y(block: i32) -> i32 {
    mth::floor_div(block, Y_SPACING)
}
#[inline]
fn grid_z(block: i32) -> i32 {
    block >> 4
}
#[inline]
fn from_grid_x(grid: i32, off: i32) -> i32 {
    (grid << 4) + off
}
#[inline]
fn from_grid_y(grid: i32, off: i32) -> i32 {
    grid * Y_SPACING + off
}
#[inline]
fn from_grid_z(grid: i32, off: i32) -> i32 {
    (grid << 4) + off
}

/// `Aquifer.FluidStatus` (`Aquifer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidStatus {
    pub fluid_level: i32,
    pub fluid_type: BlockState,
}

impl FluidStatus {
    pub fn at(self, block_y: i32, air: BlockState) -> BlockState {
        if block_y < self.fluid_level {
            self.fluid_type
        } else {
            air
        }
    }
}

/// `NoiseBasedChunkGenerator.createFluidPicker` (`NoiseBasedChunkGenerator`).
///
/// `water`/`lava` are *literal* `Blocks.WATER`/`Blocks.LAVA`: the aquifer's
/// branch decisions compare against those registry singletons and not against
/// `default_fluid` (`Aquifer`, `Aquifer`), which a datapack
/// may replace (`default_fluid: glass` in the noise comparison stage).
#[derive(Clone, Copy, Debug)]
pub struct FluidPicker {
    pub sea_level: i32,
    pub default_fluid: BlockState,
    pub water: BlockState,
    pub lava: BlockState,
    pub air: BlockState,
}

impl FluidPicker {
    pub fn new(sea_level: i32, default_fluid: BlockState) -> Self {
        Self {
            sea_level,
            default_fluid,
            water: *WATER_STATE,
            lava: *LAVA_STATE,
            air: BlockState::AIR,
        }
    }

    pub fn compute_fluid(&self, _x: i32, y: i32, _z: i32) -> FluidStatus {
        if y < (-54).min(self.sea_level) {
            FluidStatus {
                fluid_level: -54,
                fluid_type: self.lava,
            }
        } else {
            FluidStatus {
                fluid_level: self.sea_level,
                fluid_type: self.default_fluid,
            }
        }
    }
}

fn is_lava(state: BlockState, lava: BlockState) -> bool {
    state.block() == lava.block()
}
fn is_water(state: BlockState, water: BlockState) -> bool {
    state.block() == water.block()
}

#[inline]
fn similarity(distance_sqr1: i32, distance_sqr2: i32) -> f64 {
    1.0 - (distance_sqr2 - distance_sqr1) as f64 / 25.0
}

/// Routed density fields the aquifer samples (`Aquifer`).
#[derive(Clone, Copy, Debug)]
pub enum AquiferNoise {
    Barrier,
    Floodedness,
    Spread,
    Lava,
}

/// Host that can sample aquifer density fields and preliminary surface.
pub trait AquiferSampler {
    fn eval(&mut self, which: AquiferNoise, ctx: FunctionContext) -> f32;
    fn prelim(&mut self, x: i32, z: i32) -> i32;
}

/// Inclusive block box a `NoiseChunk` samples: the port of vanilla
/// `DensityVolume`. A chunk is 16 x 16 columns; a base-height or base-column
/// query samples one column (`NoiseBasedChunkGenerator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleVolume {
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub min_z: i32,
    pub max_z: i32,
}

impl SampleVolume {
    /// The 16 x 16 chunk at `(chunk_x, chunk_z)`, `height` blocks from `min_y`.
    pub fn chunk(chunk_x: i32, chunk_z: i32, min_y: i32, height: i32) -> Self {
        let min_x = chunk_x << 4;
        let min_z = chunk_z << 4;
        Self {
            min_x,
            max_x: min_x + 15,
            min_y,
            max_y: min_y + height - 1,
            min_z,
            max_z: min_z + 15,
        }
    }

    /// The single column at `(x, z)`, `height` blocks from `min_y`.
    pub fn column(x: i32, z: i32, min_y: i32, height: i32) -> Self {
        Self {
            min_x: x,
            max_x: x,
            min_y,
            max_y: min_y + height - 1,
            min_z: z,
            max_z: z,
        }
    }

    pub fn height(&self) -> i32 {
        self.max_y - self.min_y + 1
    }

    /// The grid-cell box this volume's aquifer caches over
    /// (`Aquifer`).
    pub fn aquifer_grid(self) -> AquiferGrid {
        AquiferGrid {
            min_x: grid_x(self.min_x + SAMPLE_OFFSET_X),
            max_x: grid_x(self.max_x + SAMPLE_OFFSET_X) + 1,
            min_y: grid_y(self.min_y + SAMPLE_OFFSET_Y) - 1,
            max_y: grid_y(self.max_y + SAMPLE_OFFSET_Y) + 1,
            min_z: grid_z(self.min_z + SAMPLE_OFFSET_Z),
            max_z: grid_z(self.max_z + SAMPLE_OFFSET_Z) + 1,
        }
    }
}

/// Inclusive grid-cell box an aquifer caches over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AquiferGrid {
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub min_z: i32,
    pub max_z: i32,
}

impl AquiferGrid {
    /// The block box `maxSurfaceLevel` scans, as `[min_x, min_z, max_x, max_z]`
    /// (`Aquifer`).
    pub fn surface_scan_bounds(&self) -> [i32; 4] {
        [
            from_grid_x(self.min_x, 0),
            from_grid_z(self.min_z, 0),
            from_grid_x(self.max_x, 9),
            from_grid_z(self.max_z, 9),
        ]
    }
}

/// Exact non-wrapping `BlockPos` coordinate bounds for 26-bit X/Z and 12-bit Y
/// when adding `SAMPLE_OFFSET` and `[0..=1]` / `[-1..=1]` grid offsets plus jitter.
const SAFE_BLOCKPOS_XZ_MIN: i32 = -33_554_427;
const SAFE_BLOCKPOS_XZ_MAX: i32 = 33_554_420;
const SAFE_BLOCKPOS_Y_MIN: i32 = -2029;
const SAFE_BLOCKPOS_Y_MAX: i32 = 2026;

#[inline(always)]
fn in_safe_blockpos_box(x: i32, y: i32, z: i32) -> bool {
    (SAFE_BLOCKPOS_XZ_MIN..=SAFE_BLOCKPOS_XZ_MAX).contains(&x)
        && (SAFE_BLOCKPOS_Y_MIN..=SAFE_BLOCKPOS_Y_MAX).contains(&y)
        && (SAFE_BLOCKPOS_XZ_MIN..=SAFE_BLOCKPOS_XZ_MAX).contains(&z)
}

#[derive(Clone, Copy)]
struct AnchorSlot {
    key: (i32, i32, i32),
    valid: bool,
    lx: [i32; 12],
    ly: [i32; 12],
    lz: [i32; 12],
    idx: [usize; 12],
}

impl AnchorSlot {
    const EMPTY: Self = Self {
        key: (0, 0, 0),
        valid: false,
        lx: [0; 12],
        ly: [0; 12],
        lz: [0; 12],
        idx: [0; 12],
    };
}

const SIMD_SCALAR: u8 = 0;
#[cfg(target_arch = "x86_64")]
const SIMD_AVX2: u8 = 1;
#[cfg(target_arch = "x86_64")]
const SIMD_AVX512: u8 = 2;

/// 64-shard bounded lock-free paged cache of pure aquifer grid cell `FluidStatus`
/// values keyed by `(gx, gy, gz)` + `FluidPicker` tag.
///
/// Each chunk's aquifer grid spans `3 × 3` `(gx, gz)` columns (`16`-block spacing),
/// so every `(gx, gy, gz)` cell is queried by up to **9 neighboring chunks**. Sharing
/// `FluidStatus` across chunks eliminates ~89% of redundant `compute_fluid` calls
/// (13 `prelim` lookups + `exclusion` + `floodedness`/`spread`/`lava` 3D noises)
/// while remaining 100% bit-exact.
const AQUIFER_SHARDS: usize = 64;
const AQUIFER_PAGES_PER_SHARD: usize = 4;
const AQUIFER_PAGE_MIN_GY: i32 = -7;
const AQUIFER_PAGE_Y: usize = 36;
const AQUIFER_PAGE_SLOTS: usize = 8 * 8 * AQUIFER_PAGE_Y;

#[inline(always)]
fn pack_fluid_status(s: FluidStatus) -> u64 {
    ((s.fluid_level as u32) as u64) | ((s.fluid_type.0 as u64) << 32) | (1u64 << 63)
}

#[inline(always)]
fn unpack_fluid_status(v: u64) -> Option<FluidStatus> {
    if v == 0 {
        None
    } else {
        Some(FluidStatus {
            fluid_level: (v as u32) as i32,
            fluid_type: BlockState(((v >> 32) & 0xFFFF) as u16),
        })
    }
}

#[derive(Debug)]
struct AquiferPage {
    slots: Box<[AtomicU64]>,
}

impl AquiferPage {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(AQUIFER_PAGE_SLOTS);
        for _ in 0..AQUIFER_PAGE_SLOTS {
            slots.push(AtomicU64::new(0));
        }
        Self {
            slots: slots.into_boxed_slice(),
        }
    }

    #[inline(always)]
    fn slot_index(gx: i32, gy: i32, gz: i32) -> usize {
        let lx = (gx & 7) as usize;
        let lz = (gz & 7) as usize;
        let ly = (gy - AQUIFER_PAGE_MIN_GY) as usize;
        ((lz << 3) | lx) * AQUIFER_PAGE_Y + ly
    }

    #[inline(always)]
    fn get(&self, gx: i32, gy: i32, gz: i32) -> Option<FluidStatus> {
        unpack_fluid_status(self.slots[Self::slot_index(gx, gy, gz)].load(Ordering::Relaxed))
    }

    #[inline(always)]
    fn store(&self, gx: i32, gy: i32, gz: i32, status: FluidStatus) {
        let idx = Self::slot_index(gx, gy, gz);
        self.slots[idx].store(pack_fluid_status(status), Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub struct SharedAquiferCache {
    shards: Box<[parking_lot::Mutex<FxHashMap<(i32, i32, u64), Arc<AquiferPage>>>; AQUIFER_SHARDS]>,
}

impl SharedAquiferCache {
    pub fn new() -> Self {
        let v: Vec<_> = (0..AQUIFER_SHARDS)
            .map(|_| parking_lot::Mutex::new(FxHashMap::default()))
            .collect();
        Self {
            shards: v.into_boxed_slice().try_into().ok().expect("64 shards"),
        }
    }

    #[inline(always)]
    fn shard_idx(px: i32, pz: i32) -> usize {
        let h = (px as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (pz as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        ((h ^ (h >> 32)) as usize) & (AQUIFER_SHARDS - 1)
    }

    fn get_or_create_page(&self, px: i32, pz: i32, global_tag: u64) -> Arc<AquiferPage> {
        let key = (px, pz, global_tag);
        let mut map = self.shards[Self::shard_idx(px, pz)].lock();
        if let Some(page) = map.get(&key) {
            return Arc::clone(page);
        }
        if map.len() >= AQUIFER_PAGES_PER_SHARD {
            if let Some(&evict) = map.keys().next() {
                map.remove(&evict);
            }
        }
        let page = Arc::new(AquiferPage::new());
        map.insert(key, Arc::clone(&page));
        page
    }

    pub fn clear_and_shrink(&self) -> usize {
        let mut dropped = 0usize;
        for shard in self.shards.iter() {
            let mut map = shard.lock();
            dropped += map.len();
            map.clear();
            map.shrink_to_fit();
        }
        dropped
    }
}

impl Default for SharedAquiferCache {
    fn default() -> Self {
        Self::new()
    }
}

enum LazyExclusion {
    Deferred(Option<crate::density::DensityFunction>),
    Ready(Box<crate::density_sampler::PointDensitySampler>),
}

impl LazyExclusion {
    #[inline]
    fn sample(&mut self, ctx: FunctionContext) -> f32 {
        match self {
            LazyExclusion::Ready(sampler) => sampler.sample(ctx),
            LazyExclusion::Deferred(df) => {
                let df = df.take().expect("exclusion density function");
                let mut sampler = Box::new(
                    crate::density_sampler::PointDensitySampler::for_quart_columns(df),
                );
                let v = sampler.sample(ctx);
                *self = LazyExclusion::Ready(sampler);
                v
            }
        }
    }
}

/// `Aquifer.NoiseBasedAquifer` (`Aquifer`).
pub struct NoiseBasedAquifer {
    pub barrier_fn: (usize, u32),
    pub floodedness_fn: (usize, u32),
    pub spread_fn: (usize, u32),
    pub lava_fn: (usize, u32),
    /// Strict finite upper bound on `|barrier_noise|` when `barrier_fn` is a
    /// pure unshifted all-Perlin `Node::Noise` with no `CacheOnce` wrapper.
    barrier_max_abs: Option<f64>,
    /// True iff all four aquifer channels (`barrier`, `floodedness`, `spread`,
    /// `lava`) have no `CacheOnce` or stateful wrapper side effects.
    channels_pure: bool,
    /// `aquifers.exclusion` (`Aquifer.Config.exclusion`), lazily materialized into
    /// a `PointDensitySampler` only when an uncached aquifer cell is computed.
    exclusion: LazyExclusion,
    positional: PositionalRandomFactory,
    aquifer_cache: Vec<Option<FluidStatus>>,
    aquifer_location_cache: Vec<i64>,
    pub global: FluidPicker,
    global_tag: u64,
    shared_cache: Option<Arc<SharedAquiferCache>>,
    pinned_pages: [Option<((i32, i32), Arc<AquiferPage>)>; 4],
    should_schedule: bool,
    skip_sampling_above_y: i32,
    min_grid_x: i32,
    min_grid_y: i32,
    min_grid_z: i32,
    grid_size_x: i32,
    grid_size_z: i32,
    /// 8-slot direct-mapped cache indexed by `(x&1, y&1, z&1)` parity so a
    /// `4×8×4` cell never thrashes across anchor boundaries.
    anchor_slots: [AnchorSlot; 8],
}

/// Certified uniform (or Y-split) fluid status for a noise cell (`EG6`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UniformCellStatus {
    Uniform(FluidStatus),
    SplitY {
        split_y: i32,
        lo: FluidStatus,
        hi: FluidStatus,
    },
}

impl NoiseBasedAquifer {
    /// `NoiseBasedAquifer` constructor (`Aquifer`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        volume: SampleVolume,
        positional: PositionalRandomFactory,
        global: FluidPicker,
        barrier: (usize, u32),
        floodedness: (usize, u32),
        spread: (usize, u32),
        lava: (usize, u32),
        exclusion: crate::density::DensityFunction,
        max_prelim: i32,
        barrier_max_abs: Option<f64>,
        channels_pure: bool,
    ) -> Self {
        let grid = volume.aquifer_grid();
        let min_grid_x = grid.min_x;
        let grid_size_x = grid.max_x - grid.min_x + 1;
        let min_grid_y = grid.min_y;
        let grid_size_y = grid.max_y - grid.min_y + 1;
        let min_grid_z = grid.min_z;
        let grid_size_z = grid.max_z - grid.min_z + 1;
        let total = (grid_size_x * grid_size_y * grid_size_z) as usize;
        let skip_sampling_above_grid_y = grid_y(adjust_surface_level(max_prelim) + 12) - -1;
        let skip_sampling_above_y = from_grid_y(skip_sampling_above_grid_y, 11) - 1;
        let global_tag = ((global.sea_level as u32) as u64) | ((global.default_fluid.0 as u64) << 32);
        Self {
            barrier_fn: barrier,
            floodedness_fn: floodedness,
            spread_fn: spread,
            lava_fn: lava,
            barrier_max_abs,
            channels_pure,
            exclusion: LazyExclusion::Deferred(Some(exclusion)),
            positional,
            aquifer_cache: vec![None; total],
            aquifer_location_cache: vec![i64::MAX; total],
            global,
            global_tag,
            shared_cache: None,
            pinned_pages: [const { None }; 4],
            should_schedule: false,
            skip_sampling_above_y,
            min_grid_x,
            min_grid_y,
            min_grid_z,
            grid_size_x,
            grid_size_z,
            anchor_slots: [AnchorSlot::EMPTY; 8],
        }
    }

    pub fn with_shared_cache(mut self, shared_cache: Option<Arc<SharedAquiferCache>>) -> Self {
        self.shared_cache = shared_cache;
        self
    }

    #[inline(always)]
    fn grid_coords_of(&self, index: usize) -> (i32, i32, i32) {
        let idx = index as i32;
        let sx = self.grid_size_x;
        let sz = self.grid_size_z;
        let dx = idx % sx;
        let t = idx / sx;
        let dz = t % sz;
        let dy = t / sz;
        (self.min_grid_x + dx, self.min_grid_y + dy, self.min_grid_z + dz)
    }

    #[inline]
    fn lookup_shared_page(&mut self, px: i32, pz: i32) -> Option<usize> {
        let key = (px, pz);
        for (i, slot) in self.pinned_pages.iter().enumerate() {
            if let Some((k, _)) = slot {
                if *k == key {
                    return Some(i);
                }
            }
        }
        let cache = self.shared_cache.as_deref()?;
        let page = cache.get_or_create_page(px, pz, self.global_tag);
        for (i, slot) in self.pinned_pages.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some((key, page));
                return Some(i);
            }
        }
        None
    }

    #[inline(always)]
    fn index(&self, gx: i32, gy: i32, gz: i32) -> usize {
        let x = gx - self.min_grid_x;
        let y = gy - self.min_grid_y;
        let z = gz - self.min_grid_z;
        ((y * self.grid_size_z + z) * self.grid_size_x + x) as usize
    }

    #[inline(always)]
    fn ensure_location(&mut self, gx: i32, gy: i32, gz: i32, index: usize) -> i64 {
        let existing = self.aquifer_location_cache[index];
        if existing != i64::MAX {
            existing
        } else {
            let mut random = self.positional.at(gx, gy, gz);
            let loc = block_pos_as_long(
                from_grid_x(gx, random.next_int_bound(X_RANGE)),
                from_grid_y(gy, random.next_int_bound(Y_RANGE)),
                from_grid_z(gz, random.next_int_bound(Z_RANGE)),
            );
            self.aquifer_location_cache[index] = loc;
            loc
        }
    }

    #[inline(always)]
    fn ensure_anchor_slot(&mut self, x_anchor: i32, y_anchor: i32, z_anchor: i32) -> usize {
        let slot_i = (((x_anchor & 1) << 2) | ((y_anchor & 1) << 1) | (z_anchor & 1)) as usize;
        let anchor = (x_anchor, y_anchor, z_anchor);
        if self.anchor_slots[slot_i].valid && self.anchor_slots[slot_i].key == anchor {
            return slot_i;
        }
        let mut lx = [0i32; 12];
        let mut ly = [0i32; 12];
        let mut lz = [0i32; 12];
        let mut idx = [0usize; 12];
        let mut k = 0usize;
        for x1 in 0..=1 {
            let spaced_x = x_anchor + x1;
            for y1 in -1..=1 {
                let spaced_y = y_anchor + y1;
                for z1 in 0..=1 {
                    let spaced_z = z_anchor + z1;
                    let index = self.index(spaced_x, spaced_y, spaced_z);
                    let location = self.ensure_location(spaced_x, spaced_y, spaced_z, index);
                    lx[k] = block_pos_x(location);
                    ly[k] = block_pos_y(location);
                    lz[k] = block_pos_z(location);
                    idx[k] = index;
                    k += 1;
                }
            }
        }
        self.anchor_slots[slot_i] = AnchorSlot {
            key: anchor,
            valid: true,
            lx,
            ly,
            lz,
            idx,
        };
        slot_i
    }

    pub fn should_schedule_fluid_update(&self) -> bool {
        self.should_schedule
    }

    #[inline(always)]
    pub(crate) fn clear_should_schedule(&mut self) {
        self.should_schedule = false;
    }

    #[inline(always)]
    pub(crate) fn skip_sampling_above_y(&self) -> i32 {
        self.skip_sampling_above_y
    }

    /// Certifies whether every `density <= 0.0` block inside the box
    /// `[x0..x0+w) × [y0..y0+h) × [z0..z0+w)` shares a single `FluidStatus` `S`
    /// with `should_schedule == false` (zero barriers, zero fluid updates).
    ///
    /// Uses the exact affine Voronoi box margin over the cell's single anchor:
    /// - If `min_{b != a} min_{x ∈ B} (d_b(x) - d_a(x)) >= 45`, anchor `a` wins
    ///   strictly everywhere with `diff12 >= 45 > 44`.
    /// - Otherwise, any anchor `b` with `min_diff >= 69` can never participate
    ///   within `diff <= 44` (`d_b - d_0 >= 69`, and when `d_1 - d_0 <= 24`,
    ///   `d_b - d_1 >= 69 - 24 = 45 > 44`). If all remaining active anchors have
    ///   identical `FluidStatus == S`, barriers return `0.0` and no fluid update
    ///   can trigger.
    /// Certify whether every `density <= 0.0` block in the cell `[x0..x0+w) × [y0..y0+h) × [z0..z0+w)`
    /// resolves to a single `FluidStatus` (or two Y-bands split at `Y_SPACING = 12` boundary) with
    /// `should_schedule == false`, avoiding per-block Voronoi + barrier sampling (`EG6`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_uniform_cell_status<S: AquiferSampler + ?Sized>(
        &mut self,
        x0: i32,
        y0: i32,
        z0: i32,
        w: i32,
        h: i32,
        sampler: &mut S,
    ) -> Option<UniformCellStatus> {
        if !self.channels_pure || is_lava(self.global.default_fluid, self.global.lava) {
            return None;
        }
        let x1 = x0 + w - 1;
        let y1 = y0 + h - 1;
        let z1 = z0 + w - 1;
        if y1 > self.skip_sampling_above_y || y0 < (-54).min(self.global.sea_level) {
            return None;
        }
        if x0 < SAFE_BLOCKPOS_XZ_MIN
            || x1 > SAFE_BLOCKPOS_XZ_MAX
            || z0 < SAFE_BLOCKPOS_XZ_MIN
            || z1 > SAFE_BLOCKPOS_XZ_MAX
            || y0 < SAFE_BLOCKPOS_Y_MIN
            || y1 > SAFE_BLOCKPOS_Y_MAX
        {
            return None;
        }
        let xa0 = grid_x(x0 + SAMPLE_OFFSET_X);
        let xa1 = grid_x(x1 + SAMPLE_OFFSET_X);
        let ya0 = grid_y(y0 + SAMPLE_OFFSET_Y);
        let ya1 = grid_y(y1 + SAMPLE_OFFSET_Y);
        let za0 = grid_z(z0 + SAMPLE_OFFSET_Z);
        let za1 = grid_z(z1 + SAMPLE_OFFSET_Z);
        let single_anchor = xa0 == xa1 && ya0 == ya1 && za0 == za1;

        // Pass 1 (zero compute): check already-cached entries across the cell's
        // anchor union `[xa0..=xa1+1] × [ya0-1..=ya1+1] × [za0..=za1+1]`.
        let mut union_uniform = true;
        let mut seen: Option<FluidStatus> = None;
        let mut any_uncached = false;
        'peek: for gy in (ya0 - 1)..=(ya1 + 1) {
            let y_base = (gy - self.min_grid_y) * self.grid_size_z;
            for gz in za0..=(za1 + 1) {
                let z_base = (y_base + (gz - self.min_grid_z)) * self.grid_size_x;
                for gx in xa0..=(xa1 + 1) {
                    let index = (z_base + (gx - self.min_grid_x)) as usize;
                    match self.aquifer_cache[index] {
                        Some(st) => match seen {
                            None => seen = Some(st),
                            Some(first) if first != st => {
                                union_uniform = false;
                                break 'peek;
                            }
                            Some(_) => {}
                        },
                        None => any_uncached = true,
                    }
                }
            }
        }
        if union_uniform && !any_uncached {
            if let Some(s) = seen {
                return Some(UniformCellStatus::Uniform(s));
            }
        }
        if single_anchor {
            return self
                .try_uniform_single_anchor(xa0, ya0, za0, x0, y0, z0, w, h, sampler)
                .map(UniformCellStatus::Uniform);
        }
        // `EG6`: 66.7% of Y-cells cross a `Y_SPACING = 12` boundary (`ya1 == ya0 + 1`).
        // Split along `y_split = ya1 * Y_SPACING - SAMPLE_OFFSET_Y` into two single-anchor
        // sub-boxes when XZ is single-anchor, certifying either `Uniform` or `SplitY`.
        if xa0 == xa1 && za0 == za1 && ya1 == ya0 + 1 {
            let y_split = ya1 * Y_SPACING - SAMPLE_OFFSET_Y;
            if y_split > y0 && y_split <= y1 {
                let lo_s = self.try_uniform_single_anchor(
                    xa0, ya0, za0, x0, y0, z0, w, y_split - y0, sampler,
                );
                if let Some(lo) = lo_s {
                    if let Some(hi) = self.try_uniform_single_anchor(
                        xa0, ya1, za0, x0, y_split, z0, w, y1 - y_split + 1, sampler,
                    ) {
                        return Some(if lo == hi {
                            UniformCellStatus::Uniform(lo)
                        } else {
                            UniformCellStatus::SplitY {
                                split_y: y_split,
                                lo,
                                hi,
                            }
                        });
                    }
                }
            }
        }
        if union_uniform {
            // Multi-anchor cell where all cached union entries agree: lazily
            // resolve remaining entries (bailing on the first mismatch).
            let mut first = seen;
            for gy in (ya0 - 1)..=(ya1 + 1) {
                let y_base = (gy - self.min_grid_y) * self.grid_size_z;
                for gz in za0..=(za1 + 1) {
                    let z_base = (y_base + (gz - self.min_grid_z)) * self.grid_size_x;
                    for gx in xa0..=(xa1 + 1) {
                        let index = (z_base + (gx - self.min_grid_x)) as usize;
                        let st = if let Some(s) = self.aquifer_cache[index] {
                            s
                        } else {
                            self.ensure_location(gx, gy, gz, index);
                            self.get_aquifer_status(index, sampler)
                        };
                        match first {
                            None => first = Some(st),
                            Some(f) if f != st => return None,
                            Some(_) => {}
                        }
                    }
                }
            }
            return first.map(UniformCellStatus::Uniform);
        }
        // Multi-anchor XZ/Y split: check each single-anchor sub-box; if every sub-box
        // certifies the same `FluidStatus`, the whole cell is uniform.
        if xa1 - xa0 <= 1 && ya1 - ya0 <= 1 && za1 - za0 <= 1 {
            let x_split = if xa1 > xa0 { xa1 * X_SPACING - SAMPLE_OFFSET_X } else { x1 + 1 };
            let y_split = if ya1 > ya0 { ya1 * Y_SPACING - SAMPLE_OFFSET_Y } else { y1 + 1 };
            let z_split = if za1 > za0 { za1 * Z_SPACING - SAMPLE_OFFSET_Z } else { z1 + 1 };
            let mut agreed: Option<FluidStatus> = None;
            for (ya, by0, by1) in [
                (ya0, y0, (y_split - 1).min(y1)),
                (ya1, y_split, y1),
            ] {
                if by0 > by1 {
                    continue;
                }
                for (xa, bx0, bx1) in [
                    (xa0, x0, (x_split - 1).min(x1)),
                    (xa1, x_split, x1),
                ] {
                    if bx0 > bx1 {
                        continue;
                    }
                    for (za, bz0, bz1) in [
                        (za0, z0, (z_split - 1).min(z1)),
                        (za1, z_split, z1),
                    ] {
                        if bz0 > bz1 {
                            continue;
                        }
                        let st = self.try_uniform_single_anchor_rect(
                            xa,
                            ya,
                            za,
                            bx0,
                            by0,
                            bz0,
                            bx1 - bx0 + 1,
                            by1 - by0 + 1,
                            bz1 - bz0 + 1,
                            sampler,
                        )?;
                        match agreed {
                            None => agreed = Some(st),
                            Some(prev) if prev != st => return None,
                            Some(_) => {}
                        }
                    }
                }
            }
            return agreed.map(UniformCellStatus::Uniform);
        }
        None
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_uniform_single_anchor<S: AquiferSampler + ?Sized>(
        &mut self,
        xa: i32,
        ya: i32,
        za: i32,
        x0: i32,
        y0: i32,
        z0: i32,
        w: i32,
        h: i32,
        sampler: &mut S,
    ) -> Option<FluidStatus> {
        self.try_uniform_single_anchor_rect(xa, ya, za, x0, y0, z0, w, h, w, sampler)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_uniform_single_anchor_rect<S: AquiferSampler + ?Sized>(
        &mut self,
        xa: i32,
        ya: i32,
        za: i32,
        x0: i32,
        y0: i32,
        z0: i32,
        wx_len: i32,
        hy_len: i32,
        wz_len: i32,
        sampler: &mut S,
    ) -> Option<FluidStatus> {
        let slot_i = self.ensure_anchor_slot(xa, ya, za);
        let slot = self.anchor_slots[slot_i];

        // Pick the anchor closest to the sub-box midpoint as the reference candidate `a`.
        let mx = x0 + (wx_len >> 1);
        let my = y0 + (hy_len >> 1);
        let mz = z0 + (wz_len >> 1);
        let mut best_a = 0usize;
        let mut best_d = i32::MAX;
        for k in 0..12 {
            let dx = slot.lx[k] - mx;
            let dy = slot.ly[k] - my;
            let dz = slot.lz[k] - mz;
            let d = dx * dx + dy * dy + dz * dz;
            if d <= best_d {
                best_d = d;
                best_a = k;
            }
        }

        let ax = slot.lx[best_a] - x0;
        let ay = slot.ly[best_a] - y0;
        let az = slot.lz[best_a] - z0;
        let an2 = ax * ax + ay * ay + az * az;
        let wx = wx_len - 1;
        let hy = hy_len - 1;
        let wz = wz_len - 1;

        let mut min_margin = i32::MAX;
        let mut active_mask = 0u16;
        for b in 0..12 {
            if b == best_a {
                continue;
            }
            let bx = slot.lx[b] - x0;
            let by = slot.ly[b] - y0;
            let bz = slot.lz[b] - z0;
            let min_diff = (bx * bx + by * by + bz * bz)
                - an2
                - 2 * ((bx - ax).max(0) * wx + (by - ay).max(0) * hy + (bz - az).max(0) * wz);
            if min_diff < min_margin {
                min_margin = min_diff;
            }
            if min_diff < 69 {
                active_mask |= 1u16 << b;
            }
        }

        let s = self.get_aquifer_status(slot.idx[best_a], sampler);
        if min_margin >= 45 {
            return Some(s);
        }
        let mut mask = active_mask;
        while mask != 0 {
            let b = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if self.get_aquifer_status(slot.idx[b], sampler) != s {
                return None;
            }
        }
        Some(s)
    }

    /// `NoiseBasedAquifer.computeSubstance` (`Aquifer`).
    #[inline]
    pub fn compute_substance(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut dyn AquiferSampler,
    ) -> Option<BlockState> {
        self.compute_substance_generic(ctx, density, sampler)
    }

    #[inline]
    pub(crate) fn compute_substance_generic<S: AquiferSampler + ?Sized>(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut S,
    ) -> Option<BlockState> {
        #[cfg(target_arch = "x86_64")]
        {
            if crate::has_fast_avx512() {
                return unsafe { self.compute_substance_avx512_generic(ctx, density, sampler) };
            }
            #[cfg(target_feature = "avx2")]
            {
                return unsafe { self.compute_substance_avx2_generic(ctx, density, sampler) };
            }
            #[cfg(not(target_feature = "avx2"))]
            if std::arch::is_x86_feature_detected!("avx2") {
                return unsafe { self.compute_substance_avx2_generic(ctx, density, sampler) };
            }
        }
        #[allow(unreachable_code)]
        self.compute_substance_impl::<S, SIMD_SCALAR>(ctx, density, sampler)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    pub(crate) unsafe fn compute_substance_avx512_generic<S: AquiferSampler + ?Sized>(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut S,
    ) -> Option<BlockState> {
        self.compute_substance_impl::<S, SIMD_AVX512>(ctx, density, sampler)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    pub(crate) unsafe fn compute_substance_avx2_generic<S: AquiferSampler + ?Sized>(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut S,
    ) -> Option<BlockState> {
        self.compute_substance_impl::<S, SIMD_AVX2>(ctx, density, sampler)
    }

    #[inline(always)]
    pub(crate) fn compute_substance_scalar_generic<S: AquiferSampler + ?Sized>(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut S,
    ) -> Option<BlockState> {
        #[allow(unreachable_code)]
        self.compute_substance_impl::<S, SIMD_SCALAR>(ctx, density, sampler)
    }

    #[inline(always)]
    fn compute_substance_impl<S: AquiferSampler + ?Sized, const SIMD_MODE: u8>(
        &mut self,
        ctx: FunctionContext,
        density: f64,
        sampler: &mut S,
    ) -> Option<BlockState> {
        if density > 0.0 {
            self.should_schedule = false;
            return None;
        }
        let pos_x = ctx.x;
        let pos_y = ctx.y;
        let pos_z = ctx.z;
        let global_fluid = self.global.compute_fluid(pos_x, pos_y, pos_z);
        if pos_y > self.skip_sampling_above_y {
            self.should_schedule = false;
            return Some(global_fluid.at(pos_y, self.global.air));
        }
        if is_lava(global_fluid.at(pos_y, self.global.air), self.global.lava) {
            self.should_schedule = false;
            return Some(self.global.lava);
        }

        let x_anchor = grid_x(pos_x + SAMPLE_OFFSET_X);
        let y_anchor = grid_y(pos_y + SAMPLE_OFFSET_Y);
        let z_anchor = grid_z(pos_z + SAMPLE_OFFSET_Z);
        let slot_i = self.ensure_anchor_slot(x_anchor, y_anchor, z_anchor);
        let safe_box = in_safe_blockpos_box(pos_x, pos_y, pos_z);
        let (dists, (d0, k0, d1, k1)) = {
            let slot = &self.anchor_slots[slot_i];
            #[cfg(target_arch = "x86_64")]
            if SIMD_MODE == SIMD_AVX512 {
                unsafe {
                    compute_anchor_dists_and_top2_avx512(
                        &slot.lx, &slot.ly, &slot.lz, pos_x, pos_y, pos_z, safe_box,
                    )
                }
            } else if SIMD_MODE == SIMD_AVX2 {
                unsafe {
                    compute_anchor_dists_and_top2_avx2(
                        &slot.lx, &slot.ly, &slot.lz, pos_x, pos_y, pos_z, safe_box,
                    )
                }
            } else {
                let dists = compute_anchor_dists_12_scalar(
                    &slot.lx, &slot.ly, &slot.lz, pos_x, pos_y, pos_z,
                );
                let top2 = if safe_box {
                    select_top2_packed(&dists)
                } else {
                    select_top2_scalar(&dists)
                };
                (dists, top2)
            }
            #[cfg(target_arch = "aarch64")]
            {
                let dists = compute_anchor_dists_12_neon(
                    &slot.lx, &slot.ly, &slot.lz, pos_x, pos_y, pos_z,
                );
                let top2 = if safe_box {
                    select_top2_packed(&dists)
                } else {
                    select_top2_scalar(&dists)
                };
                (dists, top2)
            }
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            {
                let dists = compute_anchor_dists_12_scalar(
                    &slot.lx, &slot.ly, &slot.lz, pos_x, pos_y, pos_z,
                );
                let top2 = if safe_box {
                    select_top2_packed(&dists)
                } else {
                    select_top2_scalar(&dists)
                };
                (dists, top2)
            }
        };
        let closest_idx0 = self.anchor_slots[slot_i].idx[k0];
        let closest_idx1 = self.anchor_slots[slot_i].idx[k1];

        let closest1 = self.get_aquifer_status(closest_idx0, sampler);
        let fluid_state = closest1.at(pos_y, self.global.air);
        // `similarity(d0, d1) = 1.0 - (d1 - d0) / 25.0`:
        // `<= 0.0` iff `d1 - d0 >= 25`; `>= FLOWING_UPDATE_SIMULARITY (-0.76)` iff `d1 - d0 <= 44`.
        let diff12 = d1 as i64 - d0 as i64;
        if diff12 >= 25 {
            if diff12 <= 44 {
                let closest2 = self.get_aquifer_status(closest_idx1, sampler);
                self.should_schedule = closest1 != closest2;
            } else {
                self.should_schedule = false;
            }
            return Some(fluid_state);
        }
        let similarity12 = similarity(d0, d1);

        let water = self.global.water;
        if is_water(fluid_state, water)
            && is_lava(
                self.global
                    .compute_fluid(pos_x, pos_y - 1, pos_z)
                    .at(pos_y - 1, self.global.air),
                self.global.lava,
            )
        {
            self.should_schedule = true;
            return Some(fluid_state);
        }

        let mut barrier_noise_value = f64::NAN;
        let closest2 = self.get_aquifer_status(closest_idx1, sampler);
        if self.pressure_blocks(
            ctx,
            density,
            similarity12,
            &mut barrier_noise_value,
            closest1,
            closest2,
            sampler,
        ) {
            self.should_schedule = false;
            return None;
        }

        let (d2, k2, d3, k3) = if safe_box {
            select_top34_packed(&dists, k0, k1)
        } else {
            select_top34_scalar(&dists, k0, k1)
        };
        let diff13 = d2 as i64 - d0 as i64;
        let diff23 = d2 as i64 - d1 as i64;
        let may_flow12 = closest1 != closest2;

        if self.channels_pure {
            if diff23 > 44 {
                self.should_schedule = may_flow12;
                return Some(fluid_state);
            }
            if diff13 >= 25 && diff23 >= 25 && may_flow12 {
                self.should_schedule = true;
                return Some(fluid_state);
            }
        }

        let closest_idx2 = self.anchor_slots[slot_i].idx[k2];
        let closest3 = self.get_aquifer_status(closest_idx2, sampler);
        if diff13 < 25 {
            let similarity13 = similarity(d0, d2);
            if self.pressure_blocks(
                ctx,
                density,
                similarity12 * similarity13,
                &mut barrier_noise_value,
                closest1,
                closest3,
                sampler,
            ) {
                self.should_schedule = false;
                return None;
            }
        }

        if diff23 < 25 {
            let similarity23 = similarity(d1, d2);
            if self.pressure_blocks(
                ctx,
                density,
                similarity12 * similarity23,
                &mut barrier_noise_value,
                closest2,
                closest3,
                sampler,
            ) {
                self.should_schedule = false;
                return None;
            }
        }

        let may_flow23 = diff23 <= 44 && closest2 != closest3;
        let may_flow13 = diff13 <= 44 && closest1 != closest3;
        if !may_flow12 && !may_flow23 && !may_flow13 {
            let diff14 = d3 as i64 - d0 as i64;
            if self.channels_pure {
                if diff13 <= 44 && diff14 <= 44 {
                    let closest_idx3 = self.anchor_slots[slot_i].idx[k3];
                    let closest4 = self.get_aquifer_status(closest_idx3, sampler);
                    self.should_schedule = closest1 != closest4;
                } else {
                    self.should_schedule = false;
                }
            } else {
                let closest_idx3 = self.anchor_slots[slot_i].idx[k3];
                let closest4 = self.get_aquifer_status(closest_idx3, sampler);
                self.should_schedule = diff13 <= 44 && diff14 <= 44 && closest1 != closest4;
            }
        } else {
            self.should_schedule = true;
        }
        Some(fluid_state)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn pressure_blocks<S: AquiferSampler + ?Sized>(
        &self,
        ctx: FunctionContext,
        density: f64,
        scale: f64,
        barrier_noise_value: &mut f64,
        s1: FluidStatus,
        s2: FluidStatus,
        sampler: &mut S,
    ) -> bool {
        let pos_y = ctx.y;
        let type1 = s1.at(pos_y, self.global.air);
        let type2 = s2.at(pos_y, self.global.air);
        let lava = self.global.lava;
        // Literal WATER/LAVA comparison matching fluid-barrier semantics.
        let water = self.global.water;
        if (is_lava(type1, lava) && is_water(type2, water))
            || (is_water(type1, water) && is_lava(type2, lava))
        {
            return density + scale * 2.0 > 0.0;
        }
        let fluid_y_diff = (s1.fluid_level - s2.fluid_level).abs();
        if fluid_y_diff == 0 {
            return density + scale * 0.0 > 0.0;
        }
        let average_fluid_y = 0.5 * (s1.fluid_level + s2.fluid_level) as f64;
        let how_far = pos_y as f64 + 0.5 - average_fluid_y;
        let base_value = fluid_y_diff as f64 / 2.0;
        let distance_from_barrier = base_value - how_far.abs();
        let gradient = if how_far > 0.0 {
            let center = 0.0 + distance_from_barrier;
            if center > 0.0 {
                center / 1.5
            } else {
                center / 2.5
            }
        } else {
            let center = 3.0 + distance_from_barrier;
            if center > 0.0 {
                center / 3.0
            } else {
                center / 10.0
            }
        };
        let noise_value = if !(gradient < -2.0) && !(gradient > 2.0) {
            if barrier_noise_value.is_nan() {
                if let Some(b_max) = self.barrier_max_abs {
                    // Exact IEEE-754 RN monotonicity (scale > 0, |n| <= b_max):
                    if density + scale * (2.0 * (b_max + gradient)) <= 0.0 {
                        return false;
                    }
                    if density + scale * (2.0 * (-b_max + gradient)) > 0.0 {
                        return true;
                    }
                }
                let n = sampler.eval(AquiferNoise::Barrier, ctx) as f64;
                *barrier_noise_value = n;
                n
            } else {
                *barrier_noise_value
            }
        } else {
            0.0
        };
        density + scale * (2.0 * (noise_value + gradient)) > 0.0
    }

    fn get_aquifer_status<S: AquiferSampler + ?Sized>(
        &mut self,
        index: usize,
        sampler: &mut S,
    ) -> FluidStatus {
        if let Some(s) = self.aquifer_cache[index] {
            return s;
        }
        if self.channels_pure && self.shared_cache.is_some() {
            let (gx, gy, gz) = self.grid_coords_of(index);
            let dy = gy - AQUIFER_PAGE_MIN_GY;
            if dy >= 0
                && (dy as usize) < AQUIFER_PAGE_Y
                && in_safe_blockpos_box(from_grid_x(gx, 0), from_grid_y(gy, 0), from_grid_z(gz, 0))
                && in_safe_blockpos_box(
                    from_grid_x(gx, X_RANGE - 1),
                    from_grid_y(gy, Y_RANGE - 1),
                    from_grid_z(gz, Z_RANGE - 1),
                )
            {
                if let Some(slot_i) = self.lookup_shared_page(gx >> 3, gz >> 3) {
                    if let Some(status) = self.pinned_pages[slot_i]
                        .as_ref()
                        .unwrap()
                        .1
                        .get(gx, gy, gz)
                    {
                        self.aquifer_cache[index] = Some(status);
                        return status;
                    }
                    let location = self.aquifer_location_cache[index];
                    let status = self.compute_fluid(
                        block_pos_x(location),
                        block_pos_y(location),
                        block_pos_z(location),
                        sampler,
                    );
                    self.pinned_pages[slot_i]
                        .as_ref()
                        .unwrap()
                        .1
                        .store(gx, gy, gz, status);
                    self.aquifer_cache[index] = Some(status);
                    return status;
                }
            }
        }
        let location = self.aquifer_location_cache[index];
        let status = self.compute_fluid(
            block_pos_x(location),
            block_pos_y(location),
            block_pos_z(location),
            sampler,
        );
        self.aquifer_cache[index] = Some(status);
        status
    }

    fn compute_fluid<S: AquiferSampler + ?Sized>(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        sampler: &mut S,
    ) -> FluidStatus {
        let global_fluid = self.global.compute_fluid(x, y, z);
        let mut lowest_prelim = i32::MAX;
        let top_of_cell = y + 12;
        let bottom_of_cell = y - 12;
        let mut surface_at_center_under = false;

        for offset in SURFACE_SAMPLING_OFFSETS {
            let sample_x = x + (offset[0] << 4);
            let sample_z = z + (offset[1] << 4);
            let preliminary = sampler.prelim(sample_x, sample_z);
            let adjusted = adjust_surface_level(preliminary);
            let start = offset[0] == 0 && offset[1] == 0;
            if start && bottom_of_cell > adjusted {
                return global_fluid;
            }
            let pokes = top_of_cell > adjusted;
            if pokes || start {
                let at_surface = self.global.compute_fluid(sample_x, adjusted, sample_z);
                if !at_surface.at(adjusted, self.global.air).is_air() {
                    if start {
                        surface_at_center_under = true;
                    }
                    if pokes {
                        return at_surface;
                    }
                }
            }
            lowest_prelim = lowest_prelim.min(preliminary);
        }

        let fluid_surface = self.compute_surface_level(
            x,
            y,
            z,
            global_fluid,
            lowest_prelim,
            surface_at_center_under,
            sampler,
        );
        FluidStatus {
            fluid_level: fluid_surface,
            fluid_type: self.compute_fluid_type(x, y, z, global_fluid, fluid_surface, sampler),
        }
    }

    fn compute_surface_level<S: AquiferSampler + ?Sized>(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        global_fluid: FluidStatus,
        lowest_prelim: i32,
        surface_at_center_under: bool,
        sampler: &mut S,
    ) -> i32 {
        let context = FunctionContext::new(x, y, z);
        // `this.exclusion.sampleValue(x, y, z) > 0.0` (`Aquifer`, `computeSurfaceLevel`,
        // 26.3): the `aquifers.exclusion` function, `min(-0.225 - erosion, max(depth - 0.9, 0))`,
        // evaluated at the point. Through the chunk's cell-cached wrappers it read a stale erosion.
        let exclusion = f64::from(self.exclusion.sample(context));
        let (partial, full) = if exclusion > 0.0 {
            (-1.0, -1.0)
        } else {
            let distance_below = lowest_prelim + 8 - y;
            let floodedness_factor = if surface_at_center_under {
                mth::clamped_map(distance_below as f64, 0.0, 64.0, 1.0, 0.0)
            } else {
                0.0
            };
            let floodedness_noise = mth::clamp(sampler.eval(AquiferNoise::Floodedness, context) as f64, -1.0, 1.0);
            let fully_flooded_threshold = mth::map(floodedness_factor, 1.0, 0.0, -0.3, 0.8);
            let partially_flooded_threshold = mth::map(floodedness_factor, 1.0, 0.0, -0.8, 0.4);
            (
                floodedness_noise - partially_flooded_threshold,
                floodedness_noise - fully_flooded_threshold,
            )
        };
        if full > 0.0 {
            global_fluid.fluid_level
        } else if partial > 0.0 {
            self.compute_randomized_fluid_surface_level(x, y, z, lowest_prelim, sampler)
        } else {
            WAY_BELOW_MIN_Y
        }
    }

    fn compute_randomized_fluid_surface_level<S: AquiferSampler + ?Sized>(
        &self,
        x: i32,
        y: i32,
        z: i32,
        lowest_prelim: i32,
        sampler: &mut S,
    ) -> i32 {
        let cell_x = mth::floor_div(x, 16);
        let cell_y = mth::floor_div(y, 40);
        let cell_z = mth::floor_div(z, 16);
        let middle_y = cell_y * 40 + 20;
        let spread = sampler.eval(
            AquiferNoise::Spread,
            FunctionContext::new(cell_x, cell_y, cell_z),
        ) * 10.0;
        let quantized = mth::quantize(spread as f64, 3);
        let target = middle_y + quantized;
        lowest_prelim.min(target)
    }

    fn compute_fluid_type<S: AquiferSampler + ?Sized>(
        &self,
        x: i32,
        y: i32,
        z: i32,
        global_fluid: FluidStatus,
        fluid_surface_level: i32,
        sampler: &mut S,
    ) -> BlockState {
        let mut fluid_type = global_fluid.fluid_type;
        if fluid_surface_level <= -10
            && fluid_surface_level != WAY_BELOW_MIN_Y
            && global_fluid.fluid_type != self.global.lava
        {
            let cell_x = mth::floor_div(x, 64);
            let cell_y = mth::floor_div(y, 40);
            let cell_z = mth::floor_div(z, 64);
            let lava_noise = sampler.eval(
                AquiferNoise::Lava,
                FunctionContext::new(cell_x, cell_y, cell_z),
            );
            if lava_noise.abs() > 0.3 {
                fluid_type = self.global.lava;
            }
        }
        fluid_type
    }
}

/// `Aquifer.createDisabled` (`Aquifer`).
pub fn disabled_substance(density: f64, ctx: FunctionContext, picker: FluidPicker) -> Option<BlockState> {
    if density > 0.0 {
        None
    } else {
        Some(
            picker
                .compute_fluid(ctx.x, ctx.y, ctx.z)
                .at(ctx.y, picker.air),
        )
    }
}

#[inline]
pub fn adjust_surface_level(preliminary: i32) -> i32 {
    preliminary + 8
}

pub enum Aquifer {
    Disabled(FluidPicker),
    Noise(NoiseBasedAquifer),
}

impl Aquifer {
    pub fn should_schedule_fluid_update(&self) -> bool {
        match self {
            Aquifer::Disabled(_) => false,
            Aquifer::Noise(a) => a.should_schedule_fluid_update(),
        }
    }
}

#[inline(always)]
fn select_top2_packed(dists: &[i32; 12]) -> (i32, usize, i32, usize) {
    let mut best0 = u16::MAX;
    let mut best1 = u16::MAX;
    for (k, &d) in dists.iter().enumerate() {
        let key = ((d as u16) << 4) | (15 - k as u16);
        if key < best0 {
            best1 = best0;
            best0 = key;
        } else if key < best1 {
            best1 = key;
        }
    }
    (
        (best0 >> 4) as i32,
        (15 - (best0 & 15)) as usize,
        (best1 >> 4) as i32,
        (15 - (best1 & 15)) as usize,
    )
}

#[inline(always)]
fn select_top34_packed(dists: &[i32; 12], k0: usize, k1: usize) -> (i32, usize, i32, usize) {
    let mut best2 = u16::MAX;
    let mut best3 = u16::MAX;
    for (k, &d) in dists.iter().enumerate() {
        if k == k0 || k == k1 {
            continue;
        }
        let key = ((d as u16) << 4) | (15 - k as u16);
        if key < best2 {
            best3 = best2;
            best2 = key;
        } else if key < best3 {
            best3 = key;
        }
    }
    (
        (best2 >> 4) as i32,
        (15 - (best2 & 15)) as usize,
        (best3 >> 4) as i32,
        (15 - (best3 & 15)) as usize,
    )
}

#[inline(always)]
fn select_top2_scalar(dists: &[i32; 12]) -> (i32, usize, i32, usize) {
    let (mut d0, mut d1) = (i32::MAX, i32::MAX);
    let (mut k0, mut k1) = (0usize, 0usize);
    for (k, &d) in dists.iter().enumerate() {
        if d0 >= d {
            d1 = d0;
            k1 = k0;
            d0 = d;
            k0 = k;
        } else if d1 >= d {
            d1 = d;
            k1 = k;
        }
    }
    (d0, k0, d1, k1)
}

#[inline(always)]
fn select_top34_scalar(dists: &[i32; 12], k0: usize, k1: usize) -> (i32, usize, i32, usize) {
    let (mut d2, mut d3) = (i32::MAX, i32::MAX);
    let (mut k2, mut k3) = (0usize, 0usize);
    for (k, &d) in dists.iter().enumerate() {
        if k == k0 || k == k1 {
            continue;
        }
        if d2 >= d {
            d3 = d2;
            k3 = k2;
            d2 = d;
            k2 = k;
        } else if d3 >= d {
            d3 = d;
            k3 = k;
        }
    }
    (d2, k2, d3, k3)
}

#[inline(always)]
fn compute_anchor_dists_12_scalar(
    lx: &[i32; 12],
    ly: &[i32; 12],
    lz: &[i32; 12],
    px: i32,
    py: i32,
    pz: i32,
) -> [i32; 12] {
    let mut dists = [0i32; 12];
    for k in 0..12 {
        let dx = lx[k].wrapping_sub(px);
        let dy = ly[k].wrapping_sub(py);
        let dz = lz[k].wrapping_sub(pz);
        dists[k] = dx
            .wrapping_mul(dx)
            .wrapping_add(dy.wrapping_mul(dy))
            .wrapping_add(dz.wrapping_mul(dz));
    }
    dists
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn packed_top2_sse41(
    d8: std::arch::x86_64::__m256i,
    d4: std::arch::x86_64::__m128i,
) -> (i32, usize, i32, usize) {
    use std::arch::x86_64::*;

    // Exact packed `u16` top-2 via SSE4.1 `phminposuw` (`_mm_minpos_epu16`):
    // key_k = ((d_k as u16) << 4) | (15 - k). Because low 4 bits are unique
    // across all 12 lanes, `cmpeq_epi16` masks out only the winning lane.
    let d8_u16 = _mm_packus_epi32(
        _mm256_castsi256_si128(d8),
        _mm256_extracti128_si256(d8, 1),
    );
    let d4_u16 = _mm_packus_epi32(d4, d4);
    let tie_lo = _mm_setr_epi16(15, 14, 13, 12, 11, 10, 9, 8);
    let tie_hi = _mm_setr_epi16(7, 6, 5, 4, -1, -1, -1, -1);
    let k_lo = _mm_or_si128(_mm_slli_epi16(d8_u16, 4), tie_lo);
    let k_hi = _mm_or_si128(_mm_slli_epi16(d4_u16, 4), tie_hi);

    let min_lo = _mm_extract_epi16(_mm_minpos_epu16(k_lo), 0) as u16;
    let min_hi = _mm_extract_epi16(_mm_minpos_epu16(k_hi), 0) as u16;

    let (best0, best1) = if min_lo < min_hi {
        let k_lo2 = _mm_or_si128(k_lo, _mm_cmpeq_epi16(k_lo, _mm_set1_epi16(min_lo as i16)));
        let min_lo2 = _mm_extract_epi16(_mm_minpos_epu16(k_lo2), 0) as u16;
        (min_lo, min_lo2.min(min_hi))
    } else {
        let k_hi2 = _mm_or_si128(k_hi, _mm_cmpeq_epi16(k_hi, _mm_set1_epi16(min_hi as i16)));
        let min_hi2 = _mm_extract_epi16(_mm_minpos_epu16(k_hi2), 0) as u16;
        (min_hi, min_hi2.min(min_lo))
    };

    (
        (best0 >> 4) as i32,
        (15 - (best0 & 15)) as usize,
        (best1 >> 4) as i32,
        (15 - (best1 & 15)) as usize,
    )
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn compute_anchor_dists_and_top2_avx2(
    lx: &[i32; 12],
    ly: &[i32; 12],
    lz: &[i32; 12],
    px: i32,
    py: i32,
    pz: i32,
    safe_box: bool,
) -> ([i32; 12], (i32, usize, i32, usize)) {
    use std::arch::x86_64::*;

    let mut out = [0i32; 12];
    unsafe {
        let vpx8 = _mm256_set1_epi32(px);
        let vpy8 = _mm256_set1_epi32(py);
        let vpz8 = _mm256_set1_epi32(pz);
        let dx8 = _mm256_sub_epi32(_mm256_loadu_si256(lx.as_ptr() as *const __m256i), vpx8);
        let dy8 = _mm256_sub_epi32(_mm256_loadu_si256(ly.as_ptr() as *const __m256i), vpy8);
        let dz8 = _mm256_sub_epi32(_mm256_loadu_si256(lz.as_ptr() as *const __m256i), vpz8);
        let d8 = _mm256_add_epi32(
            _mm256_add_epi32(_mm256_mullo_epi32(dx8, dx8), _mm256_mullo_epi32(dy8, dy8)),
            _mm256_mullo_epi32(dz8, dz8),
        );
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, d8);

        let vpx4 = _mm256_castsi256_si128(vpx8);
        let vpy4 = _mm256_castsi256_si128(vpy8);
        let vpz4 = _mm256_castsi256_si128(vpz8);
        let dx4 = _mm_sub_epi32(_mm_loadu_si128(lx.as_ptr().add(8) as *const __m128i), vpx4);
        let dy4 = _mm_sub_epi32(_mm_loadu_si128(ly.as_ptr().add(8) as *const __m128i), vpy4);
        let dz4 = _mm_sub_epi32(_mm_loadu_si128(lz.as_ptr().add(8) as *const __m128i), vpz4);
        let d4 = _mm_add_epi32(
            _mm_add_epi32(_mm_mullo_epi32(dx4, dx4), _mm_mullo_epi32(dy4, dy4)),
            _mm_mullo_epi32(dz4, dz4),
        );
        _mm_storeu_si128(out.as_mut_ptr().add(8) as *mut __m128i, d4);

        if !safe_box {
            return (out, select_top2_scalar(&out));
        }
        (out, packed_top2_sse41(d8, d4))
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[inline]
unsafe fn compute_anchor_dists_and_top2_avx512(
    lx: &[i32; 12],
    ly: &[i32; 12],
    lz: &[i32; 12],
    px: i32,
    py: i32,
    pz: i32,
    safe_box: bool,
) -> ([i32; 12], (i32, usize, i32, usize)) {
    use std::arch::x86_64::*;
    const MASK12: __mmask16 = 0x0FFF;
    let mut out = [0i32; 12];
    unsafe {
        let vpx = _mm512_set1_epi32(px);
        let vpy = _mm512_set1_epi32(py);
        let vpz = _mm512_set1_epi32(pz);
        let dx = _mm512_sub_epi32(_mm512_maskz_loadu_epi32(MASK12, lx.as_ptr()), vpx);
        let dy = _mm512_sub_epi32(_mm512_maskz_loadu_epi32(MASK12, ly.as_ptr()), vpy);
        let dz = _mm512_sub_epi32(_mm512_maskz_loadu_epi32(MASK12, lz.as_ptr()), vpz);
        let d = _mm512_add_epi32(
            _mm512_add_epi32(_mm512_mullo_epi32(dx, dx), _mm512_mullo_epi32(dy, dy)),
            _mm512_mullo_epi32(dz, dz),
        );
        _mm512_mask_storeu_epi32(out.as_mut_ptr(), MASK12, d);

        if !safe_box {
            return (out, select_top2_scalar(&out));
        }
        let d8 = _mm512_castsi512_si256(d);
        let d4 = _mm512_extracti32x4_epi32::<2>(d);
        (out, packed_top2_sse41(d8, d4))
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn compute_anchor_dists_12_neon(
    lx: &[i32; 12],
    ly: &[i32; 12],
    lz: &[i32; 12],
    px: i32,
    py: i32,
    pz: i32,
) -> [i32; 12] {
    use std::arch::aarch64::*;
    let mut out = [0i32; 12];
    // SAFETY: NEON is mandatory on aarch64; slices have exact length 12 (3 x 4 i32s).
    unsafe {
        let vpx = vdupq_n_s32(px);
        let vpy = vdupq_n_s32(py);
        let vpz = vdupq_n_s32(pz);
        for chunk in [0usize, 4, 8] {
            let dx = vsubq_s32(vld1q_s32(lx.as_ptr().add(chunk)), vpx);
            let dy = vsubq_s32(vld1q_s32(ly.as_ptr().add(chunk)), vpy);
            let dz = vsubq_s32(vld1q_s32(lz.as_ptr().add(chunk)), vpz);
            let d = vaddq_s32(
                vaddq_s32(vmulq_s32(dx, dx), vmulq_s32(dy, dy)),
                vmulq_s32(dz, dz),
            );
            vst1q_s32(out.as_mut_ptr().add(chunk), d);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_top4_matches_scalar_on_heavy_ties() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u32 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u32
        };
        for round in 0..5_000 {
            let mut dists = [0i32; 12];
            let modulus = match round % 4 {
                0 => 4,     // heavy multi-way ties
                1 => 25,    // similarity boundary
                2 => 1285,  // full safe-box range [0, 1284]
                _ => 1,     // all 12 equal!
            };
            for d in &mut dists {
                *d = (next_u32() % modulus) as i32;
            }
            let (pd0, pk0, pd1, pk1) = select_top2_packed(&dists);
            let (sd0, sk0, sd1, sk1) = select_top2_scalar(&dists);
            assert_eq!((pd0, pk0, pd1, pk1), (sd0, sk0, sd1, sk1), "top2 mismatch on {dists:?}");

            let (pd2, pk2, pd3, pk3) = select_top34_packed(&dists, pk0, pk1);
            let (sd2, sk2, sd3, sk3) = select_top34_scalar(&dists, sk0, sk1);
            assert_eq!((pd2, pk2, pd3, pk3), (sd2, sk2, sd3, sk3), "top34 mismatch on {dists:?}");
        }
    }

    #[test]
    fn safe_blockpos_box_rejects_wrapping_boundaries() {
        assert!(in_safe_blockpos_box(0, 0, 0));
        assert!(in_safe_blockpos_box(SAFE_BLOCKPOS_XZ_MIN, SAFE_BLOCKPOS_Y_MIN, SAFE_BLOCKPOS_XZ_MAX));
        assert!(in_safe_blockpos_box(SAFE_BLOCKPOS_XZ_MAX, SAFE_BLOCKPOS_Y_MAX, SAFE_BLOCKPOS_XZ_MIN));
        // Exact wrap boundaries caught by adversarial verification:
        assert!(!in_safe_blockpos_box(0, -2032, 0));
        assert!(!in_safe_blockpos_box(0, -2030, 0));
        assert!(!in_safe_blockpos_box(0, 2027, 0));
        assert!(!in_safe_blockpos_box(-33_554_428, 0, 0));
        assert!(!in_safe_blockpos_box(33_554_421, 0, 0));
    }

    #[test]
    fn anchor_dists_12_simd_matches_scalar() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_i32 = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 32) as i32
        };
        for round in 0..512 {
            // Alternate between safe-box aquifer distances (`|dx|,|dz| <= 20`, `|dy| <= 22`,
            // `d <= 1284 < 4096`) and wide out-of-box coordinates (`safe_box = false`).
            let safe_box = round % 2 == 0;
            let px = next_i32() % 4096;
            let py = next_i32() % 2000;
            let pz = next_i32() % 4096;
            let mut lx = [0i32; 12];
            let mut ly = [0i32; 12];
            let mut lz = [0i32; 12];
            for i in 0..12 {
                if safe_box {
                    lx[i] = px + (next_i32() % 21);
                    ly[i] = py + (next_i32() % 23);
                    lz[i] = pz + (next_i32() % 21);
                } else {
                    lx[i] = next_i32() % 4096;
                    ly[i] = next_i32() % 4096;
                    lz[i] = next_i32() % 4096;
                }
            }
            let scalar = compute_anchor_dists_12_scalar(&lx, &ly, &lz, px, py, pz);
            let scalar_top2 = select_top2_scalar(&scalar);
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let (d_avx2, t_avx2) = unsafe {
                        compute_anchor_dists_and_top2_avx2(&lx, &ly, &lz, px, py, pz, safe_box)
                    };
                    assert_eq!(d_avx2, scalar);
                    assert_eq!(t_avx2, scalar_top2);
                }
                if crate::has_fast_avx512() {
                    let (d_512, t_512) = unsafe {
                        compute_anchor_dists_and_top2_avx512(&lx, &ly, &lz, px, py, pz, safe_box)
                    };
                    assert_eq!(d_512, scalar);
                    assert_eq!(t_512, scalar_top2);
                }
            }
            #[cfg(target_arch = "aarch64")]
            {
                let d_neon = compute_anchor_dists_12_neon(&lx, &ly, &lz, px, py, pz);
                assert_eq!(d_neon, scalar);
            }
        }
    }
}
