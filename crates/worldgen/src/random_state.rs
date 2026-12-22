//! `RandomState` / `NoiseRouter` wiring (`RandomState`, `NoiseRouter`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

mod prelim;

pub use prelim::PrelimCache;
pub(crate) use prelim::PrelimLocalPages;

use rustc_hash::FxHashMap;
use serde_json::Value;

use mc_random::{PositionalRandomFactory, RandomSource, WorldgenAlgorithm};

use crate::density::{Compiler, DensityFunction, FunctionContext};
use crate::synth263;
use crate::vanilla_assets::AssetTable;

pub static NOISE: AssetTable = AssetTable::new(|a| a.noise);
pub static DENSITY_FUNCTION: AssetTable = AssetTable::new(|a| a.density_function);
pub static NOISE_SETTINGS: AssetTable = AssetTable::new(|a| a.noise_settings);
pub static MATERIAL_RULE: AssetTable = AssetTable::new(|a| a.material_rule);
pub static MATERIAL_CONDITION: AssetTable = AssetTable::new(|a| a.material_condition);

/// Embedded `noise_settings/<id>` JSON (the `NOISE_SETTINGS` table `build.rs`
/// generates from `assets/worldgen/noise_settings`). Used by
/// `structure::column::NoiseChunkGenerator::from_preset`, which needs the
/// settings document before any `RandomState` exists.
pub fn noise_settings_json(id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    NOISE_SETTINGS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, body)| *body)
}

// Assets are immutable once installed. Workers and seed probes have independent RNGs
// and compiled graphs, but do not need independent parses of the same documents.
static SETTINGS: LazyLock<FxHashMap<String, Arc<Value>>> = LazyLock::new(|| {
    NOISE_SETTINGS.iter().map(|&(id, json)| {
        (id.to_owned(), Arc::new(serde_json::from_str(json).expect("noise settings JSON")))
    }).collect()
});
static DENSITIES: LazyLock<Arc<FxHashMap<String, Value>>> =
    LazyLock::new(|| Arc::new(load_map(&DENSITY_FUNCTION)));
static NOISE_PARAMS: LazyLock<Arc<FxHashMap<String, synth263::NoiseParameters>>> =
    LazyLock::new(|| Arc::new(load_noise_params263()));

fn load_map(entries: &[(&str, &str)]) -> FxHashMap<String, Value> {
    let mut m = FxHashMap::default();
    for &(id, json) in entries {
        m.insert(id.to_string(), serde_json::from_str(json).unwrap());
    }
    m
}

/// The same `worldgen/noise` documents decoded as 26.3
/// `NormalNoise.Parameters` (`NormalNoise`).
fn load_noise_params263() -> FxHashMap<String, synth263::NoiseParameters> {
    let mut m = FxHashMap::default();
    for &(id, json) in NOISE {
        let v: Value = serde_json::from_str(json).unwrap();
        m.insert(id.to_string(), synth263::NoiseParameters::from_json(&v));
    }
    m
}

/// The 26.3 `NoiseRouter`'s 8 fields (`NoiseRouter`). `barrier`,
/// `fluid_level_floodedness`, `fluid_level_spread` and `lava` moved into
/// `noise_settings.aquifers` (`Aquifer.Config`, `Aquifer`),
/// `preliminary_surface_level` became `chunk_surface_level`, and the vein
/// channels are the `overworld/ore_vein/*` documents
/// (`NoiseRouterData`).
pub const ROUTER_FIELDS: &[&str] = &[
    "temperature",
    "vegetation",
    "continents",
    "erosion",
    "depth",
    "ridges",
    "chunk_surface_level",
    "final_density",
];

/// The `overworld/ore_vein/*` density documents the 26.3 fixtures carry in
/// place of the old router's `vein_*` channels (`NoiseRouterData`).
pub fn ore_vein_fields() -> impl Iterator<Item = &'static str> {
    const FIELDS: [&str; 6] = [
        "vein_toggle",
        "vein_gap",
        "vein_richness",
        "vein_mask",
        "vein_copper_density",
        "vein_iron_density",
    ];
    FIELDS.into_iter()
}

/// The six `Aquifer.Config` functions (`Aquifer`).
pub const AQUIFER_FIELDS: &[&str] = &[
    "barrier",
    "fluid_level_floodedness",
    "fluid_level_spread",
    "lava",
    "exclusion",
    "surface_level",
];

/// Monotonic source of [`PrelimCache`] / carver-cache identities. Ids are
/// never reused, so a worker-local front entry tagged with an id can never
/// alias a later cache allocated at the same address.
pub(crate) static NEXT_SHARED_CACHE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_shared_cache_id() -> u64 {
    NEXT_SHARED_CACHE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Vanilla `RandomState` for one `noise_settings` + world seed.
pub struct RandomState {
    pub positional: PositionalRandomFactory,
    pub aquifer_random: PositionalRandomFactory,
    pub ore_random: PositionalRandomFactory,
    pub use_legacy: bool,
    pub seed: i64,
    pub profile: crate::WorldgenProfile,
    /// The 26.3 `worldgen/noise` documents (`NormalNoise.Parameters`), keyed
    /// by id — the 26.3 record is a different shape from the 26.2 one.
    noise_params263: Arc<FxHashMap<String, synth263::NoiseParameters>>,
    density_json: Arc<FxHashMap<String, Value>>,
    settings_json: Arc<Value>,
    /// The 26.3 `Noise` per noise id (`RandomState.getOrCreateNoise`,
    /// `RandomState`). This is what the router samples.
    noise263_cache: FxHashMap<String, synth263::NoiseStack>,
    positional_randoms: FxHashMap<String, PositionalRandomFactory>,
    /// `chunk_surface_level` samples by column, shared by every `NoiseChunk`
    /// this state builds (`SurfaceRules.Context.lastMinSurfaceLevelUpdate`'s
    /// equivalent at 26.2; vanilla's aquifer holds one caching sampler set for
    /// the whole `RandomState`, so the preliminary-surface scan is paid once
    /// per quart column, not once per `NoiseChunk`).
    pub prelim_cache: std::sync::Arc<PrelimCache>,
    /// Shared 64-shard carver plan cache (`EG8`), shared across workers via `GenCache`.
    pub carver_cache: std::sync::Arc<crate::carver::CarverCache>,
    /// Bounded worker-local front cache for the shared carver plans
    /// (`CarverLocalCache`): one `RandomState` per worker thread, so a
    /// neighbouring target chunk's replay of the same source plans hits
    /// here with no shard lock. Entries are tagged with the full plan key,
    /// the shared cache's identity and its epoch (see
    /// `crate::carver::CarverLocalCache`).
    pub carver_local: crate::carver::CarverLocalCache,
    /// Cross-chunk `NoiseChunk` bulk-plan cache (`BulkPlanCache`): plans are
    /// a pure function of an immutable compiled graph and its wrap-layout
    /// categories, so every chunk of this state reuses the first chunk's
    /// build instead of allocating per wrapped function per chunk.
    pub(crate) bulk_plan_cache: std::sync::Arc<crate::noise_chunk::BulkPlanCache>,
    /// Shared 64-shard Overworld AOT border-column density cache (`gx ∈ {0,4}` or `gz ∈ {0,4}`),
    /// eliminating ~36% redundant `FinalInterp0` 3D noise work across neighboring chunks.
    pub border_density_cache: Option<std::sync::Arc<BorderDensityCache>>,
    /// Shared 64-shard lock-free paged aquifer `FluidStatus` cache across worker `RandomState`s,
    /// eliminating ~89% redundant `compute_fluid` work across 3×3 chunk neighborhoods.
    pub aquifer_cache: Option<std::sync::Arc<crate::aquifer::SharedAquiferCache>>,
    /// The router is compiled on first use: `--test noise` only needs the
    /// `Noise` instances, so building the density graph eagerly would make
    /// every noise check depend on the density parser. `Arc`-wrapped so all
    /// worker threads of a `GenCache` share one compiled router + L3 footprint.
    router: std::sync::OnceLock<Arc<NoiseRouter>>,
    #[cfg(feature = "vanilla-aot")]
    is_vanilla_overworld: bool,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: std::sync::OnceLock<Arc<OverworldAotNoises>>,
    #[cfg(feature = "vanilla-aot")]
    is_vanilla_nether: bool,
    #[cfg(feature = "vanilla-aot")]
    aot_nether: std::sync::OnceLock<Arc<NetherAotNoises>>,
}

/// Bounded 64-shard cross-chunk cache of Overworld AOT `FinalInterp0` border columns
/// (`(bx & 15) == 0 || (bz & 15) == 0`), avoiding ~36% duplicate 3D density evaluation
/// across neighboring chunks while preserving 100% bit-exact Vanilla output.
#[derive(Debug)]
pub struct BorderDensityCache {
    #[cfg(feature = "vanilla-aot")]
    shards: Box<[parking_lot::Mutex<BorderShard>; 64]>,
}

#[cfg(feature = "vanilla-aot")]
#[derive(Debug, Default)]
struct BorderShard {
    young: FxHashMap<(i32, i32), worldgen_vanilla_aot::CachedBorderCol>,
    old: FxHashMap<(i32, i32), worldgen_vanilla_aot::CachedBorderCol>,
    vein_young: FxHashMap<(i32, i32), [f32; 16]>,
    vein_old: FxHashMap<(i32, i32), [f32; 16]>,
}

impl BorderDensityCache {
    pub fn new() -> Self {
        #[cfg(feature = "vanilla-aot")]
        {
            let v: Vec<parking_lot::Mutex<BorderShard>> = (0..64)
                .map(|_| parking_lot::Mutex::new(BorderShard::default()))
                .collect();
            Self {
                shards: v.into_boxed_slice().try_into().ok().expect("64 shards"),
            }
        }
        #[cfg(not(feature = "vanilla-aot"))]
        {
            Self {}
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[inline(always)]
    fn shard_idx(qx: i32, qz: i32) -> usize {
        let h = (qx as u64)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (qz as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        ((h ^ (h >> 32)) as usize) & 63
    }

    #[cfg(feature = "vanilla-aot")]
    #[inline]
    pub(crate) fn get(&self, bx: i32, bz: i32) -> Option<worldgen_vanilla_aot::CachedBorderCol> {
        let key = (bx >> 2, bz >> 2);
        let shard = self.shards[Self::shard_idx(key.0, key.1)].lock();
        if let Some(&col) = shard.young.get(&key) {
            return Some(col);
        }
        shard.old.get(&key).copied()
    }

    #[cfg(feature = "vanilla-aot")]
    #[inline]
    pub(crate) fn put(&self, bx: i32, bz: i32, col: &worldgen_vanilla_aot::CachedBorderCol) {
        const YOUNG_CAP: usize = 128;
        let key = (bx >> 2, bz >> 2);
        let mut shard = self.shards[Self::shard_idx(key.0, key.1)].lock();
        if let Some(existing) = shard.young.get_mut(&key) {
            let mut new_bits = col.exact_mask & !existing.exact_mask;
            while new_bits != 0 {
                let yi = new_bits.trailing_zeros() as usize;
                new_bits &= new_bits - 1;
                existing.out0[yi] = col.out0[yi];
            }
            existing.exact_mask |= col.exact_mask;
            return;
        }
        if let Some(mut existing) = shard.old.remove(&key) {
            let mut new_bits = col.exact_mask & !existing.exact_mask;
            while new_bits != 0 {
                let yi = new_bits.trailing_zeros() as usize;
                new_bits &= new_bits - 1;
                existing.out0[yi] = col.out0[yi];
            }
            existing.exact_mask |= col.exact_mask;
            if shard.young.len() >= YOUNG_CAP {
                let young = std::mem::take(&mut shard.young);
                shard.old = young;
            }
            shard.young.insert(key, existing);
            return;
        }
        if shard.young.len() >= YOUNG_CAP {
            let young = std::mem::take(&mut shard.young);
            shard.old = young;
        }
        shard.young.insert(key, *col);
    }

    #[cfg(feature = "vanilla-aot")]
    #[inline]
    pub(crate) fn get_vein(&self, bx: i32, bz: i32) -> Option<[f32; 16]> {
        let key = (bx >> 2, bz >> 2);
        let shard = self.shards[Self::shard_idx(key.0, key.1)].lock();
        if let Some(&col) = shard.vein_young.get(&key) {
            return Some(col);
        }
        shard.vein_old.get(&key).copied()
    }

    #[cfg(feature = "vanilla-aot")]
    #[inline]
    pub(crate) fn put_vein(&self, bx: i32, bz: i32, col: &[f32; 16]) {
        const YOUNG_CAP: usize = 128;
        let key = (bx >> 2, bz >> 2);
        let mut shard = self.shards[Self::shard_idx(key.0, key.1)].lock();
        if shard.vein_young.len() >= YOUNG_CAP {
            let young = std::mem::take(&mut shard.vein_young);
            shard.vein_old = young;
        }
        shard.vein_young.insert(key, *col);
    }

    pub fn clear_and_shrink(&self) -> usize {
        #[cfg(feature = "vanilla-aot")]
        {
            let mut dropped = 0usize;
            for shard in self.shards.iter() {
                let mut s = shard.lock();
                dropped += s.young.len() + s.old.len() + s.vein_young.len() + s.vein_old.len();
                s.young.clear();
                s.young.shrink_to_fit();
                s.old.clear();
                s.old.shrink_to_fit();
                s.vein_young.clear();
                s.vein_young.shrink_to_fit();
                s.vein_old.clear();
                s.vein_old.shrink_to_fit();
            }
            dropped
        }
        #[cfg(not(feature = "vanilla-aot"))]
        {
            0
        }
    }
}

impl Default for BorderDensityCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Immutable noise table for the vanilla 26.3 Overworld AOT evaluator.
#[cfg(feature = "vanilla-aot")]
#[derive(Debug)]
pub(crate) struct OverworldAotNoises {
    noises: Vec<synth263::NoiseStack>,
    blended: (synth263::BlendedNoise, synth263::FbmSet),
    border_cache: Option<Arc<BorderDensityCache>>,
}

#[cfg(feature = "vanilla-aot")]
impl worldgen_vanilla_aot::OverworldNoises for OverworldAotNoises {
    type Col = synth263::NoiseStackColumn;
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32 {
        self.noises[id].get(x, y, z)
    }

    #[inline(always)]
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col {
        self.noises[id].column(x, z)
    }

    #[inline(always)]
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32 {
        self.noises[id].get_in_column(col, y)
    }

    #[inline(always)]
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    ) {
        self.noises[id].get_column(x, z, |i| (y_start + i as i32 * y_step) as f64 * y_scale, out);
    }

    #[inline(always)]
    fn noise_column_ys(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_scale: f64,
        ys: &[i32],
        out: &mut [f32],
    ) {
        self.noises[id].get_column(x, z, |i| ys[i] as f64 * y_scale, out);
    }

    #[inline(always)]
    fn noise_xz_batch(&self, id: usize, xs: &[f64], zs: &[f64], out: &mut [f32]) {
        self.noises[id].get_xz_batch(xs, 0.0, zs, out);
    }

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.blended.0.column(&self.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        self.blended.0.compute_in_column(&self.blended.1, col, y)
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        self.blended.0.compute_ys(&self.blended.1, x, z, ys, out);
    }

    #[inline(always)]
    fn get_border_col(&self, bx: i32, bz: i32) -> Option<worldgen_vanilla_aot::CachedBorderCol> {
        self.border_cache.as_deref().and_then(|c| c.get(bx, bz))
    }

    #[inline(always)]
    fn put_border_col(&self, bx: i32, bz: i32, col: &worldgen_vanilla_aot::CachedBorderCol) {
        if let Some(c) = self.border_cache.as_deref() {
            c.put(bx, bz, col);
        }
    }

    #[inline(always)]
    fn get_vein_border_col(&self, bx: i32, bz: i32) -> Option<[f32; 16]> {
        self.border_cache.as_deref().and_then(|c| c.get_vein(bx, bz))
    }

    #[inline(always)]
    fn put_vein_border_col(&self, bx: i32, bz: i32, col: &[f32; 16]) {
        if let Some(c) = self.border_cache.as_deref() {
            c.put_vein(bx, bz, col);
        }
    }
}

/// Immutable noise table for the vanilla 26.3 Nether AOT evaluator.
#[cfg(feature = "vanilla-aot")]
#[derive(Debug)]
pub(crate) struct NetherAotNoises {
    blended: (synth263::BlendedNoise, synth263::FbmSet),
}

#[cfg(feature = "vanilla-aot")]
impl worldgen_vanilla_aot::NetherNoises for NetherAotNoises {
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.blended.0.column(&self.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        self.blended.0.compute_in_column(&self.blended.1, col, y)
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        self.blended.0.compute_ys(&self.blended.1, x, z, ys, out);
    }
}

/// Zero-overhead AVX2 wrapper for [`OverworldAotNoises`]. Must only be constructed
/// inside a `#[target_feature(enable = "avx2")]` region after checking AVX2 support.
#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
pub(crate) struct OverworldAotNoisesAvx2<'a>(pub(crate) &'a OverworldAotNoises);

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::OverworldNoises for OverworldAotNoisesAvx2<'_> {
    type Col = synth263::NoiseStackColumn;
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32 {
        unsafe { self.0.noises[id].get_avx2(x, y, z) }
    }

    #[inline(always)]
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col {
        self.0.noises[id].column(x, z)
    }

    #[inline(always)]
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32 {
        unsafe { self.0.noises[id].get_in_column_avx2(col, y) }
    }

    #[inline(always)]
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    ) {
        unsafe {
            self.0.noises[id].get_column_avx2(
                x,
                z,
                |i| (y_start + i as i32 * y_step) as f64 * y_scale,
                out,
            );
        }
    }

    #[inline(always)]
    fn noise_column_ys(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_scale: f64,
        ys: &[i32],
        out: &mut [f32],
    ) {
        unsafe {
            self.0.noises[id].get_column_avx2(x, z, |i| ys[i] as f64 * y_scale, out);
        }
    }

    #[inline(always)]
    fn noise_xz_batch(&self, id: usize, xs: &[f64], zs: &[f64], out: &mut [f32]) {
        unsafe {
            self.0.noises[id].get_xz_batch_avx2(xs, 0.0, zs, out);
        }
    }

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        unsafe { self.0.blended.0.compute_in_column_avx2(&self.0.blended.1, col, y) }
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        unsafe { self.0.blended.0.compute_ys_avx2(&self.0.blended.1, x, z, ys, out) }
    }

    #[inline(always)]
    fn get_border_col(&self, bx: i32, bz: i32) -> Option<worldgen_vanilla_aot::CachedBorderCol> {
        self.0.border_cache.as_deref().and_then(|c| c.get(bx, bz))
    }

    #[inline(always)]
    fn put_border_col(&self, bx: i32, bz: i32, col: &worldgen_vanilla_aot::CachedBorderCol) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put(bx, bz, col);
        }
    }

    #[inline(always)]
    fn get_vein_border_col(&self, bx: i32, bz: i32) -> Option<[f32; 16]> {
        self.0.border_cache.as_deref().and_then(|c| c.get_vein(bx, bz))
    }

    #[inline(always)]
    fn put_vein_border_col(&self, bx: i32, bz: i32, col: &[f32; 16]) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put_vein(bx, bz, col);
        }
    }
}

/// Zero-overhead AVX2 wrapper for [`NetherAotNoises`]. Must only be constructed
/// inside a `#[target_feature(enable = "avx2")]` region after checking AVX2 support.
#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
pub(crate) struct NetherAotNoisesAvx2<'a>(pub(crate) &'a NetherAotNoises);

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::NetherNoises for NetherAotNoisesAvx2<'_> {
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        unsafe { self.0.blended.0.compute_in_column_avx2(&self.0.blended.1, col, y) }
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        unsafe { self.0.blended.0.compute_ys_avx2(&self.0.blended.1, x, z, ys, out) }
    }
}


/// Zero-overhead AVX-512 wrapper for [`OverworldAotNoises`]. Must only be constructed
/// inside an AVX-512 target-feature region after checking [`crate::has_fast_avx512`].
#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
pub(crate) struct OverworldAotNoisesAvx512<'a>(pub(crate) &'a OverworldAotNoises);

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::OverworldNoises for OverworldAotNoisesAvx512<'_> {
    type Col = synth263::NoiseStackColumn;
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32 {
        unsafe { self.0.noises[id].get_avx512(x, y, z) }
    }

    #[inline(always)]
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col {
        self.0.noises[id].column(x, z)
    }

    #[inline(always)]
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32 {
        unsafe { self.0.noises[id].get_in_column_avx512(col, y) }
    }

    #[inline(always)]
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    ) {
        unsafe {
            self.0.noises[id].get_column_avx512(
                x,
                z,
                |i| (y_start + i as i32 * y_step) as f64 * y_scale,
                out,
            );
        }
    }

    #[inline(always)]
    fn noise_column_ys(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_scale: f64,
        ys: &[i32],
        out: &mut [f32],
    ) {
        unsafe {
            self.0.noises[id].get_column_avx512(x, z, |i| ys[i] as f64 * y_scale, out);
        }
    }

    #[inline(always)]
    fn noise_xz_batch(&self, id: usize, xs: &[f64], zs: &[f64], out: &mut [f32]) {
        unsafe {
            self.0.noises[id].get_xz_batch_avx512(xs, 0.0, zs, out);
        }
    }

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        unsafe { self.0.blended.0.compute_in_column_avx512(&self.0.blended.1, col, y) }
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        unsafe { self.0.blended.0.compute_ys_avx512(&self.0.blended.1, x, z, ys, out) }
    }

    #[inline(always)]
    fn get_border_col(&self, bx: i32, bz: i32) -> Option<worldgen_vanilla_aot::CachedBorderCol> {
        self.0.border_cache.as_deref().and_then(|c| c.get(bx, bz))
    }

    #[inline(always)]
    fn put_border_col(&self, bx: i32, bz: i32, col: &worldgen_vanilla_aot::CachedBorderCol) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put(bx, bz, col);
        }
    }

    #[inline(always)]
    fn get_vein_border_col(&self, bx: i32, bz: i32) -> Option<[f32; 16]> {
        self.0.border_cache.as_deref().and_then(|c| c.get_vein(bx, bz))
    }

    #[inline(always)]
    fn put_vein_border_col(&self, bx: i32, bz: i32, col: &[f32; 16]) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put_vein(bx, bz, col);
        }
    }
}

/// Zero-overhead AVX-512 wrapper for [`NetherAotNoises`].
#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
pub(crate) struct NetherAotNoisesAvx512<'a>(pub(crate) &'a NetherAotNoises);

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::NetherNoises for NetherAotNoisesAvx512<'_> {
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        unsafe { self.0.blended.0.compute_in_column_avx512(&self.0.blended.1, col, y) }
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        unsafe { self.0.blended.0.compute_ys_avx512(&self.0.blended.1, x, z, ys, out) }
    }
}

/// Zero-overhead ARM64 NEON wrapper for [`OverworldAotNoises`].
#[cfg(all(target_arch = "aarch64", feature = "vanilla-aot"))]
pub(crate) struct OverworldAotNoisesNeon<'a>(pub(crate) &'a OverworldAotNoises);

#[cfg(all(target_arch = "aarch64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::OverworldNoises for OverworldAotNoisesNeon<'_> {
    type Col = synth263::NoiseStackColumn;
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32 {
        self.0.noises[id].get_neon(x, y, z)
    }

    #[inline(always)]
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col {
        self.0.noises[id].column(x, z)
    }

    #[inline(always)]
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32 {
        self.0.noises[id].get_in_column_neon(col, y)
    }

    #[inline(always)]
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    ) {
        self.0.noises[id].get_column_neon(
            x,
            z,
            |i| (y_start + i as i32 * y_step) as f64 * y_scale,
            out,
        );
    }

    #[inline(always)]
    fn noise_column_ys(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_scale: f64,
        ys: &[i32],
        out: &mut [f32],
    ) {
        self.0.noises[id].get_column_neon(x, z, |i| ys[i] as f64 * y_scale, out);
    }

    #[inline(always)]
    fn noise_xz_batch(&self, id: usize, xs: &[f64], zs: &[f64], out: &mut [f32]) {
        self.0.noises[id].get_xz_batch(xs, 0.0, zs, out);
    }

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        self.0.blended.0.compute_in_column_neon(&self.0.blended.1, col, y)
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        self.0.blended.0.compute_ys(&self.0.blended.1, x, z, ys, out);
    }

    #[inline(always)]
    fn get_border_col(&self, bx: i32, bz: i32) -> Option<worldgen_vanilla_aot::CachedBorderCol> {
        self.0.border_cache.as_deref().and_then(|c| c.get(bx, bz))
    }

    #[inline(always)]
    fn put_border_col(&self, bx: i32, bz: i32, col: &worldgen_vanilla_aot::CachedBorderCol) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put(bx, bz, col);
        }
    }

    #[inline(always)]
    fn get_vein_border_col(&self, bx: i32, bz: i32) -> Option<[f32; 16]> {
        self.0.border_cache.as_deref().and_then(|c| c.get_vein(bx, bz))
    }

    #[inline(always)]
    fn put_vein_border_col(&self, bx: i32, bz: i32, col: &[f32; 16]) {
        if let Some(c) = self.0.border_cache.as_deref() {
            c.put_vein(bx, bz, col);
        }
    }
}

/// Zero-overhead ARM64 NEON wrapper for [`NetherAotNoises`].
#[cfg(all(target_arch = "aarch64", feature = "vanilla-aot"))]
pub(crate) struct NetherAotNoisesNeon<'a>(pub(crate) &'a NetherAotNoises);

#[cfg(all(target_arch = "aarch64", feature = "vanilla-aot"))]
impl worldgen_vanilla_aot::NetherNoises for NetherAotNoisesNeon<'_> {
    type BlendedCol = synth263::BlendedNoiseColumn;

    #[inline(always)]
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol {
        self.0.blended.0.column(&self.0.blended.1, x, z)
    }

    #[inline(always)]
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32 {
        self.0.blended.0.compute_in_column_neon(&self.0.blended.1, col, y)
    }

    #[inline(always)]
    fn blended_column(&self, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        self.0.blended.0.compute_ys(&self.0.blended.1, x, z, ys, out);
    }
}

/// `NoiseRouter` (`NoiseRouter`) plus the `aquifers` sub-tree
/// (`Aquifer.Config`, `Aquifer`), which 26.3 split out of the
/// router (`docs/26.3-upgrade-diff.md` §5).
pub struct NoiseRouter {
    pub fields: FxHashMap<String, DensityFunction>,
    /// `None` when the settings have no aquifers (`aquifers` absent, which is
    /// the case for `caves`, `floating_islands`, `nether` and `end`).
    pub aquifers: Option<FxHashMap<String, DensityFunction>>,
    /// Merged 6-channel CSE-compiled climate batch graph for `PaletteSampler::new`.
    pub(crate) climate_batch16: Option<Arc<crate::climate::ClimateBatch16>>,
}

impl RandomState {
    pub fn create(settings_id: &str, seed: i64) -> Self {
        Self::create_with_profile(settings_id, seed, crate::WorldgenProfile::Vanilla)
    }

    pub fn create_with_profile(
        settings_id: &str,
        seed: i64,
        profile: crate::WorldgenProfile,
    ) -> Self {
        let settings_id = if settings_id.contains(':') {
            settings_id.to_string()
        } else {
            format!("minecraft:{settings_id}")
        };
        let settings_json = SETTINGS
            .get(&settings_id)
            .unwrap_or_else(|| panic!("unknown noise settings {settings_id}"))
            .clone();
        #[allow(unused_mut)]
        let mut rs = Self::create_with_maps(
            settings_json,
            NOISE_PARAMS.clone(),
            DENSITIES.clone(),
            seed,
            profile,
        );
        #[cfg(feature = "vanilla-aot")]
        if settings_id == "minecraft:overworld" {
            rs.is_vanilla_overworld = true;
        } else if settings_id == "minecraft:nether" {
            rs.is_vanilla_nether = true;
        }
        rs
    }

    /// Like `create`, but with an explicit `noise_settings` JSON document —
    /// used by `worldgen-diff` to match a datapack-modified reference world.
    pub fn create_with_settings(settings_json: Value, seed: i64) -> Self {
        Self::create_with_maps(
            Arc::new(settings_json),
            NOISE_PARAMS.clone(),
            DENSITIES.clone(),
            seed,
            crate::WorldgenProfile::Vanilla,
        )
    }

    /// Like `create`, but with the runtime data's `noise_settings`, `noise`
    /// and `density_function` documents (W11). Vanilla delegates to
    /// [`Self::create`] — the identical embedded-asset path.
    pub fn from_data(
        data: &crate::worldgen_data::WorldgenData,
        settings_id: &str,
        seed: i64,
    ) -> Self {
        Self::from_data_with_profile(data, settings_id, seed, crate::WorldgenProfile::Vanilla)
    }

    pub fn from_data_with_profile(
        data: &crate::worldgen_data::WorldgenData,
        settings_id: &str,
        seed: i64,
        profile: crate::WorldgenProfile,
    ) -> Self {
        match data {
            crate::worldgen_data::WorldgenData::Vanilla => {
                Self::create_with_profile(settings_id, seed, profile)
            }
            crate::worldgen_data::WorldgenData::Overlaid(_) => {
                let settings_json = data
                    .noise_settings_json(settings_id)
                    .unwrap_or_else(|| panic!("unknown noise settings {settings_id}"));
                let v: Value = serde_json::from_str(&settings_json).expect("noise settings JSON");
                Self::create_with_maps(
                    Arc::new(v),
                    data.noise_params().expect("overlaid noise table"),
                    data.density_json().expect("overlaid density table"),
                    seed,
                    profile,
                )
            }
        }
    }

    /// The generalized constructor: explicit `noise_settings` document plus
    /// the `noise` and `density_function` tables (embedded or overlaid).
    fn create_with_maps(
        settings_json: Arc<Value>,
        noise_params: Arc<FxHashMap<String, synth263::NoiseParameters>>,
        density_json: Arc<FxHashMap<String, Value>>,
        seed: i64,
        profile: crate::WorldgenProfile,
    ) -> Self {
        let use_legacy = settings_json["legacy_random_source"]
            .as_bool()
            .unwrap_or(false);
        let algo = if use_legacy {
            WorldgenAlgorithm::Legacy
        } else {
            WorldgenAlgorithm::Xoroshiro
        };
        let mut src = algo.new_instance(seed);
        let positional = src.fork_positional();
        // RandomState — fromHashOf("aquifer"|"ore").forkPositional()
        let aquifer_random = positional
            .from_hash_of("minecraft:aquifer")
            .fork_positional();
        let ore_random = positional.from_hash_of("minecraft:ore").fork_positional();
        let this = Self {
            positional,
            aquifer_random,
            ore_random,
            use_legacy,
            seed,
            profile,
            noise_params263: noise_params,
            density_json,
            settings_json,
            noise263_cache: FxHashMap::default(),
            positional_randoms: FxHashMap::default(),
            prelim_cache: std::sync::Arc::new(PrelimCache::new()),
            carver_cache: std::sync::Arc::new(crate::carver::CarverCache::new()),
            carver_local: crate::carver::CarverLocalCache::new(),
            bulk_plan_cache: std::sync::Arc::new(crate::noise_chunk::BulkPlanCache::new()),
            border_density_cache: None,
            aquifer_cache: None,
            router: std::sync::OnceLock::new(),
            #[cfg(feature = "vanilla-aot")]
            is_vanilla_overworld: false,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld: std::sync::OnceLock::new(),
            #[cfg(feature = "vanilla-aot")]
            is_vanilla_nether: false,
            #[cfg(feature = "vanilla-aot")]
            aot_nether: std::sync::OnceLock::new(),
        };
        // The router is compiled on first use by `router()`.
        this
    }

    fn compile_field(&self, value: &Value) -> DensityFunction {
        let mut compiler = Compiler::new_with_turbo(
            &self.density_json,
            &self.noise_params263,
            self.seed,
            self.use_legacy,
            self.profile.is_turbo(),
            self.positional,
        );
        let root = compiler.compile_value(value);
        compiler.finish(root)
    }

    fn compile_climate_batch16(&self, router: &Value) -> Option<Arc<crate::climate::ClimateBatch16>> {
        let mut compiler = Compiler::new_with_turbo(
            &self.density_json,
            &self.noise_params263,
            self.seed,
            self.use_legacy,
            self.profile.is_turbo(),
            self.positional,
        );
        let r_t = compiler.compile_value(&router["temperature"]);
        let r_h = compiler.compile_value(&router["vegetation"]);
        let r_c = compiler.compile_value(&router["continents"]);
        let r_e = compiler.compile_value(&router["erosion"]);
        let r_d = compiler.compile_value(&router["depth"]);
        let r_w = compiler.compile_value(&router["ridges"]);
        let df = compiler.finish(r_w);
        if !df.is_node_y_independent(r_t)
            || !df.is_node_y_independent(r_h)
            || !df.is_node_y_independent(r_c)
            || !df.is_node_y_independent(r_e)
            || !df.is_node_y_independent(r_w)
        {
            return None;
        }
        let (r_d_eff, depth_grad) = if df.is_node_y_independent(r_d) {
            (r_d, None)
        } else {
            let (tiling, from_c, to_c, from_v, to_v, y_inv, grad_is_left) =
                df.match_y_gradient_plus_yinv_at(r_d)?;
            (y_inv, Some((tiling, from_c, to_c, from_v, to_v, grad_is_left)))
        };
        Some(Arc::new(crate::climate::ClimateBatch16 {
            df,
            roots: [r_t, r_h, r_c, r_e, r_d_eff, r_w],
            depth_grad,
        }))
    }

    /// The same fields as `Sampler::from_router`, without compiling terrain or
    /// aquifers for clients that only need climate (e.g. a biome map).
    pub fn climate_sampler(&self) -> crate::climate::Sampler {
        if let Some(router) = self.router.get() {
            return crate::climate::Sampler::from_router(router.as_ref());
        }
        let router = &self.settings_json["noise_router"];
        let temperature = self.compile_field(&router["temperature"]);
        let humidity = self.compile_field(&router["vegetation"]);
        let continentalness = self.compile_field(&router["continents"]);
        let erosion = self.compile_field(&router["erosion"]);
        let depth = self.compile_field(&router["depth"]);
        let weirdness = self.compile_field(&router["ridges"]);
        let ptrs = [
            temperature.nodes_ptr(),
            humidity.nodes_ptr(),
            continentalness.nodes_ptr(),
            erosion.nodes_ptr(),
            depth.nodes_ptr(),
            weirdness.nodes_ptr(),
        ];
        crate::climate::Sampler {
            temperature,
            humidity,
            continentalness,
            erosion,
            depth,
            weirdness,
            batch16: self.compile_climate_batch16(router).map(|b| (b, ptrs)),
        }
    }

    fn build_router(&self) -> NoiseRouter {
        let mut fields = FxHashMap::default();
        let router_json = &self.settings_json["noise_router"];
        for &name in ROUTER_FIELDS {
            fields.insert(name.to_string(), self.compile_field(&router_json[name]));
        }
        let climate_batch16 = self.compile_climate_batch16(router_json);
        let aquifers = self.settings_json.get("aquifers").and_then(|a| {
            if a.is_null() {
                return None;
            }
            let mut table = FxHashMap::default();
            for &name in AQUIFER_FIELDS {
                table.insert(name.to_string(), self.compile_field(&a[name]));
            }
            Some(table)
        });
        NoiseRouter {
            fields,
            aquifers,
            climate_batch16,
        }
    }

    pub fn router(&self) -> &NoiseRouter {
        self.router
            .get_or_init(|| Arc::new(self.build_router()))
            .as_ref()
    }

    pub(crate) fn router_arc(&self) -> Arc<NoiseRouter> {
        Arc::clone(self.router.get_or_init(|| Arc::new(self.build_router())))
    }

    pub(crate) fn install_shared_router(&self, router: Arc<NoiseRouter>) {
        let _ = self.router.set(router);
    }

    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn install_shared_aot(
        &self,
        overworld: Option<Arc<OverworldAotNoises>>,
        nether: Option<Arc<NetherAotNoises>>,
    ) {
        if let Some(ow) = overworld {
            let _ = self.aot_overworld.set(ow);
        }
        if let Some(ne) = nether {
            let _ = self.aot_nether.set(ne);
        }
    }

    pub(crate) fn export_cached_noises(
        &self,
    ) -> (
        FxHashMap<String, synth263::NoiseStack>,
        FxHashMap<String, PositionalRandomFactory>,
    ) {
        (self.noise263_cache.clone(), self.positional_randoms.clone())
    }

    pub(crate) fn import_cached_noises(
        &mut self,
        noises: &FxHashMap<String, synth263::NoiseStack>,
        randoms: &FxHashMap<String, PositionalRandomFactory>,
    ) {
        for (k, v) in noises {
            self.noise263_cache.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (k, &v) in randoms {
            self.positional_randoms.entry(k.clone()).or_insert(v);
        }
    }

    /// `true` when the router compiled, i.e. this build can decode the
    /// settings document's `noise_router`.
    pub fn router_is_compiled(&self) -> bool {
        self.router.get().is_some()
    }

    pub fn router_field(&self, name: &str) -> &DensityFunction {
        self.router()
            .fields
            .get(name)
            .unwrap_or_else(|| panic!("unknown router field {name}"))
    }

    /// The router's `final_density` (`NoiseRouter.finalDensity`). It already carries the `minecraft:beardifier` term
    /// (`overworld.json`: `add(min(...), beardifier)`), evaluated per block outside `interpolated`; the chunk's
    /// `Beardifier` comes in through the sampler context (`NoiseChunk`, `with_beardifier`).
    pub fn final_density(&self) -> &DensityFunction {
        self.router_field("final_density")
    }

    /// `RandomState.getOrCreateRandomFactory` (`RandomState`):
    /// `random.fromHashOf(name).forkPositional()` cached per name — the source
    /// of `VerticalGradientConditionSource`'s per-name random.
    pub fn get_or_create_random_factory(&mut self, name: &str) -> PositionalRandomFactory {
        if let Some(&f) = self.positional_randoms.get(name) {
            return f;
        }
        let f = Self::random_factory_for(name, self.seed, self.use_legacy);
        self.positional_randoms.insert(name.to_string(), f);
        f
    }

    /// The same factory without a `RandomState` around it — needed by callers
    /// that hold only the seed (`WorldGenRegion`'s `worldgen_region_random`,
    /// `WorldGenRegion`: `randomState.getOrCreateRandomFactory(
    /// WORLDGEN_REGION_RANDOM).at(center.getPos().getWorldPosition())`).
    pub fn random_factory_for(name: &str, seed: i64, use_legacy: bool) -> PositionalRandomFactory {
        let algo = if use_legacy {
            WorldgenAlgorithm::Legacy
        } else {
            WorldgenAlgorithm::Xoroshiro
        };
        let mut src = algo.new_instance(seed);
        src.fork_positional().from_hash_of(name).fork_positional()
    }

    /// `RandomState.getOrCreateNoise` at 26.3 (`RandomState`):
    /// one `Noise` per registry key, built from its `NormalNoise` parameters.
    /// The two legacy nether channels use
    /// `createForLegacyNetherBiome` (`RandomState`).
    pub fn get_or_create_noise263(&mut self, noise_id: &str) -> &synth263::NoiseStack {
        let id = if noise_id.contains(':') {
            noise_id.to_string()
        } else {
            format!("minecraft:{noise_id}")
        };
        if !self.noise263_cache.contains_key(&id) {
            let params = self
                .noise_params263
                .get(&id)
                .unwrap_or_else(|| panic!("unknown noise {id}"))
                .clone();
            let normal = synth263::NormalNoise::new(params);
            // `Noises.instantiate` (`Noises`): the ordinary
            // per-key noise. The legacy nether biomes are NOT special-cased
            // here — only `RandomState`'s density `CompileContext
            // .createNoiseSampler` does that (`RandomState`), and
            // `noise-all` observes `getOrCreateNoise`.
            let noise = if self.profile.is_turbo() {
                normal.create_turbo(&mut self.positional.from_hash_of(&id))
            } else {
                normal.create(&mut self.positional.from_hash_of(&id))
            };
            self.noise263_cache.insert(id.clone(), noise);
        }
        self.noise263_cache.get(&id).unwrap()
    }

    /// `Noise.get(x, y, z)` through the 26.3 stack.
    pub fn noise_value(&mut self, noise_id: &str, x: f64, y: f64, z: f64) -> f32 {
        self.get_or_create_noise263(noise_id).get(x, y, z)
    }

    /// `DensitySampler.sampleValue` through a router field, or through one of
    /// the `overworld/ore_vein/*` documents that 26.3 no longer wires into the
    /// router (`NoiseRouterData`).
    pub fn density_value(&self, field: &str, x: i32, y: i32, z: i32) -> f32 {
        if let Some(f) = self.router().fields.get(field) {
            return f.compute(FunctionContext::new(x, y, z));
        }
        let id = match field {
            "vein_toggle" => "minecraft:overworld/ore_vein/toggle",
            "vein_gap" => "minecraft:overworld/ore_vein/gap",
            "vein_richness" => "minecraft:overworld/ore_vein/richness",
            "vein_mask" => "minecraft:overworld/ore_vein/mask",
            "vein_copper_density" => "minecraft:overworld/ore_vein/copper_density",
            "vein_iron_density" => "minecraft:overworld/ore_vein/iron_density",
            other => panic!("unknown router field {other}"),
        };
        self.named_density(id)
            .expect("ore vein document")
            .compute(FunctionContext::new(x, y, z))
    }

    /// The `Interval` of an inline document (diagnostics).
    pub fn range_of(&self, body: &Value) -> (f32, f32) {
        let mut c = Compiler::new_with_turbo(
            &self.density_json,
            &self.noise_params263,
            self.seed,
            self.use_legacy,
            self.profile.is_turbo(),
            self.positional,
        );
        let root = c.compile_value(body);
        let df = c.finish(root);
        (df.min_value(root), df.max_value(root))
    }

    /// Evaluate an inline `worldgen/density_function` document against this
    /// state's noise instances (diagnostics).
    pub fn eval_document(&self, body: &Value, ctx: FunctionContext) -> f32 {
        let mut c = Compiler::new_with_turbo(
            &self.density_json,
            &self.noise_params263,
            self.seed,
            self.use_legacy,
            self.profile.is_turbo(),
            self.positional,
        );
        let root = c.compile_value(body);
        c.finish(root).compute(ctx)
    }

    /// Lazily build the immutable AOT noise table for vanilla 26.3 Overworld.
    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn overworld_aot_noises(&self) -> Option<Arc<OverworldAotNoises>> {
        if !self.is_vanilla_overworld {
            return None;
        }
        Some(Arc::clone(self.aot_overworld.get_or_init(|| {
            let turbo = self.profile.is_turbo();
            let mut noises = Vec::with_capacity(worldgen_vanilla_aot::OVERWORLD_NOISE_NAMES.len());
            for &id in worldgen_vanilla_aot::OVERWORLD_NOISE_NAMES {
                let params = self
                    .noise_params263
                    .get(id)
                    .unwrap_or_else(|| panic!("unknown noise {id}"))
                    .clone();
                let normal = synth263::NormalNoise::new(params);
                let stack = if turbo {
                    normal.create_turbo(&mut self.positional.from_hash_of_id(id))
                } else {
                    normal.create(&mut self.positional.from_hash_of_id(id))
                };
                noises.push(stack);
            }
            let base_json = self
                .density_json
                .get("minecraft:overworld/base_3d_noise")
                .expect("overworld/base_3d_noise");
            let blended = synth263::BlendedNoise::from_json(base_json);
            let mut terrain = if self.use_legacy {
                RandomSource::create(self.seed)
            } else {
                self.positional.from_hash_of_id("minecraft:terrain")
            };
            let fbm = if turbo {
                blended.create_fbm_set_turbo(&mut terrain)
            } else {
                blended.create_fbm_set(&mut terrain)
            };
            Arc::new(OverworldAotNoises {
                noises,
                blended: (blended, fbm),
                border_cache: self.border_density_cache.clone(),
            })
        })))
    }

    /// Lazily build the immutable AOT noise table for vanilla 26.3 Nether.
    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn nether_aot_noises(&self) -> Option<Arc<NetherAotNoises>> {
        if !self.is_vanilla_nether {
            return None;
        }
        Some(Arc::clone(self.aot_nether.get_or_init(|| {
            let base_json = self
                .density_json
                .get("minecraft:nether/base_3d_noise")
                .expect("nether/base_3d_noise");
            let blended = synth263::BlendedNoise::from_json(base_json);
            let mut terrain = if self.use_legacy {
                RandomSource::create(self.seed)
            } else {
                self.positional.from_hash_of_id("minecraft:terrain")
            };
            let fbm = if self.profile.is_turbo() {
                blended.create_fbm_set_turbo(&mut terrain)
            } else {
                blended.create_fbm_set(&mut terrain)
            };
            Arc::new(NetherAotNoises {
                blended: (blended, fbm),
            })
        })))
    }

    /// Compile a `worldgen/density_function` document by id.
    pub fn named_density(&self, id: &str) -> Option<DensityFunction> {
        let mut c = Compiler::new_with_turbo(
            &self.density_json,
            &self.noise_params263,
            self.seed,
            self.use_legacy,
            self.profile.is_turbo(),
            self.positional,
        );
        let root = c.compile_named(id);
        #[allow(unused_mut)]
        let mut df = c.finish(root);
        #[cfg(feature = "vanilla-aot")]
        if self.is_vanilla_overworld {
            let kind = match id.strip_prefix("minecraft:").unwrap_or(id) {
                "overworld/ore_vein/toggle" => Some(worldgen_vanilla_aot::OreVeinKind::Toggle),
                "overworld/ore_vein/mask" => Some(worldgen_vanilla_aot::OreVeinKind::Mask),
                "overworld/ore_vein/copper_density" => Some(worldgen_vanilla_aot::OreVeinKind::CopperDensity),
                "overworld/ore_vein/iron_density" => Some(worldgen_vanilla_aot::OreVeinKind::IronDensity),
                "overworld/ore_vein/richness" => Some(worldgen_vanilla_aot::OreVeinKind::Richness),
                "overworld/ore_vein/gap" => Some(worldgen_vanilla_aot::OreVeinKind::Gap),
                _ => None,
            };
            if let Some(kind) = kind {
                if let Some(noises) = self.overworld_aot_noises() {
                    df = df.with_aot_ore_vein(Some((kind, noises)));
                }
            }
        }
        Some(df)
    }

    /// An `aquifers` function (`Aquifer.Config`, `Aquifer`).
    pub fn aquifer_field(&self, name: &str) -> Option<&DensityFunction> {
        self.router().aquifers.as_ref().and_then(|t| t.get(name))
    }

    pub fn settings_json(&self) -> &Value {
        &self.settings_json
    }

    /// `NoiseGeneratorSettings.spawnTarget` (`NoiseGeneratorSettings`,
    /// `spawn_target`), the list `Climate.Sampler.findSpawnPosition` fits
    /// against (`RandomState`). Datapack documents were decoded by
    /// `Overlay::from_set` at load, so the ids resolve here; a programmatic
    /// settings document is still checked (`SpawnTargetPoint.CODEC`,
    /// `SpawnTargetPoint`).
    pub fn spawn_target(&self) -> Vec<crate::climate::ParameterPoint> {
        let known_density = |density: &str| self.density_json.contains_key(density);
        self.settings_json["spawn_target"]
            .as_array()
            .map(|points| {
                points
                    .iter()
                    .map(|point| {
                        crate::climate::ParameterPoint::try_from_spawn_target_json(
                            point,
                            &known_density,
                        )
                        .unwrap_or_else(|why| panic!("spawn_target: {why}"))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// All registered noise ids (`minecraft:...`).
pub fn noise_ids() -> Vec<&'static str> {
    NOISE.iter().map(|(id, _)| *id).collect()
}

/// The embedded `worldgen/density_function` document by id (diagnostics).
pub fn density_document(id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    DENSITY_FUNCTION
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, body)| *body)
}

/// All noise_settings ids.
pub fn noise_settings_ids() -> Vec<&'static str> {
    NOISE_SETTINGS.iter().map(|(id, _)| *id).collect()
}

#[cfg(test)]
mod prelim_cache_tests {
    use super::*;

    /// `clear_and_shrink` empties every shard, bumps the epoch exactly
    /// once per call, and reports the dropped count; values recompute
    /// identically afterwards (the cache is a pure memo).
    #[test]
    fn clear_and_shrink_drops_all_and_bumps_epoch_once() {
        let cache = PrelimCache::new();
        assert_eq!(cache.epoch(), 0);
        cache.insert(0, 0, 100, 63);
        cache.insert(64, -32, 101, 64);
        cache.insert(8192, 8192, 102, 65);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(0, 0, 100), Some(63));

        assert_eq!(cache.clear_and_shrink(), 3);
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.epoch(), 1);
        assert_eq!(cache.get(0, 0, 100), None, "cleared entry misses and recomputes");

        // Reinsertion after a clear works and reads back the same value.
        cache.insert(0, 0, 100, 63);
        assert_eq!(cache.get(0, 0, 100), Some(63));
        assert_eq!(cache.clear_and_shrink(), 1);
        assert_eq!(cache.epoch(), 2);
    }

    /// Instances get distinct, never-reused ids (owner tags for
    /// worker-local fronts rely on this).
    #[test]
    fn prelim_cache_ids_are_unique() {
        let a = PrelimCache::new();
        let b = PrelimCache::new();
        assert_ne!(a.cache_id(), b.cache_id());
        assert_ne!(a.cache_id(), 0);
    }
}

pub fn sample_points(count: usize) -> Vec<(f64, f64, f64)> {
    // Integer coordinates (JSON-exact) in the W1/W2 ranges, from a fixed LCG.
    let mut r = RandomSource::create(20260930);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let x = r.next_int_bound(60_000_001) - 30_000_000;
        let z = r.next_int_bound(60_000_001) - 30_000_000;
        let y = r.next_int_bound(385) - 64;
        out.push((x as f64, y as f64, z as f64));
    }
    out
}
