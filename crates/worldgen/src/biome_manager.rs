//! `BiomeManager` zoom (`BiomeManager`).

use sha2::{Digest, Sha256};

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;

/// `LinearCongruentialGenerator.next` (`LinearCongruentialGenerator`).
#[inline(always)]
fn lcg_next(rval: i64, c: i64) -> i64 {
    let mixed = rval.wrapping_mul(rval.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
    mixed.wrapping_add(c)
}


/// `BiomeManager.getBiome` zoom (`BiomeManager`), factored out so
/// callers can feed any `NoiseBiomeSource` (the chunk biome palette with the
/// generator's `BiomeSource` fallback for surface generation) without holding
/// a `BiomeManager`: returns the quart coordinates whose noise biome wins.
pub fn zoom_quart(biome_zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    zoom_quart_memo(&mut ZoomFiddleMemo::default(), biome_zoom_seed, x, y, z)
}

/// [`zoom_quart`] with the corner fiddles of the last parent cell kept in `memo`. A corner's fiddles depend on the
/// seed and the corner's lattice coordinates only, so the blocks of one 4×4×4 parent cell reuse the eight of them.
/// Each block still adds its distances in the original order, so the result is the same bits.
#[derive(Clone, Copy)]
struct CornerCacheEntry {
    seed: i64, x: i32, y: i32, z: i32, fiddles: [f64; 3], valid: bool,
}
impl CornerCacheEntry {
    const EMPTY: Self = Self { seed: 0, x: 0, y: 0, z: 0, fiddles: [0.0; 3], valid: false };
}

thread_local! {
    static CORNER_CACHE: std::cell::RefCell<Box<[CornerCacheEntry; 2048]>> =
        std::cell::RefCell::new(Box::new([CornerCacheEntry::EMPTY; 2048]));
}

#[inline(always)]
fn corner_fiddles_cached(cache: &mut [CornerCacheEntry; 2048], seed: i64, cx: i32, cy: i32, cz: i32) -> [f64; 3] {
    let slot = (((cx & 7) as usize) << 8) | (((cz & 7) as usize) << 5) | ((cy & 31) as usize);
    let e = &mut cache[slot];
    if e.valid && e.seed == seed && e.x == cx && e.y == cy && e.z == cz {
        return e.fiddles;
    }
    let fiddles = corner_fiddles(seed, cx, cy, cz);
    *e = CornerCacheEntry { seed, x: cx, y: cy, z: cz, fiddles, valid: true };
    fiddles
}

/// Compute the argmin of the 8 squared corner distances for `zoom_quart_memo` in exact
/// IEEE-754 order `((dz + fz)^2 + (dy + fy)^2) + (dx + fx)^2` using precomputed `tz2` and
/// `tx2` and branchless non-FMA AVX-512/AVX2 vector ops (`EG9`).
#[inline(always)]
fn zoom_argmin_8(
    tz2: &[f64; 8],
    fy: &[f64; 8],
    tx2: &[f64; 8],
    fract_y: f64,
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { zoom_argmin_8_avx512(tz2, fy, tx2, fract_y) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { zoom_argmin_8_avx2(tz2, fy, tx2, fract_y) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { zoom_argmin_8_avx2(tz2, fy, tx2, fract_y) };
        }
    }
    #[allow(unreachable_code)]
    {
        let (fy0, fy1) = (fract_y, fract_y - 1.0);
        let dy = [fy0, fy0, fy1, fy1, fy0, fy0, fy1, fy1];
        let mut min_i = 0usize;
        let ty0 = dy[0] + fy[0];
        let mut min_fiddled = (tz2[0] + ty0 * ty0) + tx2[0];
        for i in 1..8 {
            let ty = dy[i] + fy[i];
            let d = (tz2[i] + ty * ty) + tx2[i];
            if min_fiddled > d {
                min_i = i;
                min_fiddled = d;
            }
        }
        min_i
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn zoom_argmin_8_avx2(
    tz2: &[f64; 8],
    fy: &[f64; 8],
    tx2: &[f64; 8],
    fract_y: f64,
) -> usize {
    use std::arch::x86_64::*;
    let dy = _mm256_setr_pd(fract_y, fract_y, fract_y - 1.0, fract_y - 1.0);
    let ty0 = _mm256_add_pd(dy, unsafe { _mm256_loadu_pd(fy.as_ptr()) });
    let d0 = _mm256_add_pd(
        _mm256_add_pd(unsafe { _mm256_loadu_pd(tz2.as_ptr()) }, _mm256_mul_pd(ty0, ty0)),
        unsafe { _mm256_loadu_pd(tx2.as_ptr()) },
    );

    let ty1 = _mm256_add_pd(dy, unsafe { _mm256_loadu_pd(fy.as_ptr().add(4)) });
    let d1 = _mm256_add_pd(
        _mm256_add_pd(unsafe { _mm256_loadu_pd(tz2.as_ptr().add(4)) }, _mm256_mul_pd(ty1, ty1)),
        unsafe { _mm256_loadu_pd(tx2.as_ptr().add(4)) },
    );

    let m4 = _mm256_min_pd(d0, d1);
    let m2 = _mm256_min_pd(m4, _mm256_permute2f128_pd::<0x01>(m4, m4));
    let m1 = _mm256_min_pd(m2, _mm256_permute_pd::<0x5>(m2));
    let mask0 = _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_EQ_OQ>(d0, m1)) as u32;
    let mask1 = _mm256_movemask_pd(_mm256_cmp_pd::<_CMP_EQ_OQ>(d1, m1)) as u32;
    ((mask1 << 4) | mask0).trailing_zeros() as usize
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512dq,avx2")]
#[inline]
unsafe fn zoom_argmin_8_avx512(
    tz2: &[f64; 8],
    fy: &[f64; 8],
    tx2: &[f64; 8],
    fract_y: f64,
) -> usize {
    use std::arch::x86_64::*;
    let (fy0, fy1) = (fract_y, fract_y - 1.0);
    let dy = _mm512_setr_pd(fy0, fy0, fy1, fy1, fy0, fy0, fy1, fy1);
    let ty = _mm512_add_pd(dy, unsafe { _mm512_loadu_pd(fy.as_ptr()) });
    let d = _mm512_add_pd(
        _mm512_add_pd(unsafe { _mm512_loadu_pd(tz2.as_ptr()) }, _mm512_mul_pd(ty, ty)),
        unsafe { _mm512_loadu_pd(tx2.as_ptr()) },
    );
    // Reduce minimum across all 8 lanes in registers; `eq_mask.trailing_zeros()`
    // selects the lowest lane attaining the minimum (exact strict-`>` tie-break).
    let m4 = _mm512_min_pd(d, _mm512_shuffle_f64x2::<0b01_00_11_10>(d, d));
    let m2 = _mm512_min_pd(m4, _mm512_shuffle_f64x2::<0b10_11_00_01>(m4, m4));
    let m1 = _mm512_min_pd(m2, _mm512_permute_pd::<0x55>(m2));
    let eq_mask = _mm512_cmp_pd_mask::<_CMP_EQ_OQ>(d, m1);
    eq_mask.trailing_zeros() as usize
}

#[inline]
pub fn zoom_quart_memo(memo: &mut ZoomFiddleMemo, biome_zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let abs_x = x.wrapping_sub(2);
    let abs_y = y.wrapping_sub(2);
    let abs_z = z.wrapping_sub(2);
    let parent_x = abs_x >> 2;
    let parent_y = abs_y >> 2;
    let parent_z = abs_z >> 2;
    let cell = (biome_zoom_seed, parent_x, parent_y, parent_z);
    if memo.cell != Some(cell) {
        let step_y = match memo.cell {
            Some((seed, px, py, pz)) if seed == biome_zoom_seed && px == parent_x && pz == parent_z => py - parent_y,
            _ => 0,
        };
        let (old_fx, old_fy, old_fz) = (memo.fx, memo.fy, memo.fz);
        CORNER_CACHE.with(|cell_cache| {
            let mut cache = cell_cache.borrow_mut();
            for i in 0..8 {
                let corner_y_bit = i & 2;
                let shared = match (step_y, corner_y_bit) {
                    (1, 2) => Some(i & !2),
                    (-1, 0) => Some(i | 2),
                    _ => None,
                };
                let [fx, fy, fz] = match shared {
                    Some(from) => [old_fx[from], old_fy[from], old_fz[from]],
                    None => corner_fiddles_cached(
                        &mut cache,
                        biome_zoom_seed,
                        parent_x + ((i >> 2) as i32),
                        parent_y + ((corner_y_bit >> 1) as i32),
                        parent_z + ((i & 1) as i32),
                    ),
                };
                memo.fx[i] = fx;
                memo.fy[i] = fy;
                memo.fz[i] = fz;
            }
        });
        memo.cell = Some(cell);
        memo.xz_sub = u8::MAX;
    }
    let xz_sub = (((abs_x & 3) << 2) | (abs_z & 3)) as u8;
    if memo.xz_sub != xz_sub {
        let fx0 = (abs_x & 3) as f64 * 0.25;
        let fx1 = fx0 - 1.0;
        let fz0 = (abs_z & 3) as f64 * 0.25;
        let fz1 = fz0 - 1.0;
        let dx = [fx0, fx0, fx0, fx0, fx1, fx1, fx1, fx1];
        let dz = [fz0, fz1, fz0, fz1, fz0, fz1, fz0, fz1];
        for i in 0..8 {
            let tx = dx[i] + memo.fx[i];
            let tz = dz[i] + memo.fz[i];
            memo.tx2[i] = tx * tx;
            memo.tz2[i] = tz * tz;
        }
        memo.xz_sub = xz_sub;
    }
    let fract_y = (abs_y & 3) as f64 * 0.25;
    let min_i = zoom_argmin_8(&memo.tz2, &memo.fy, &memo.tx2, fract_y);
    (
        parent_x + ((min_i >> 2) as i32),
        parent_y + (((min_i >> 1) & 1) as i32),
        parent_z + ((min_i & 1) as i32),
    )
}

/// `BiomeManager` (`BiomeManager`).
pub struct BiomeManager<'a> {
    source: &'a BiomeSource,
    sampler: &'a Sampler,
    biome_zoom_seed: i64,
}

impl<'a> BiomeManager<'a> {
    pub fn new(source: &'a BiomeSource, sampler: &'a Sampler, biome_zoom_seed: i64) -> Self {
        Self {
            source,
            sampler,
            biome_zoom_seed,
        }
    }

    /// Overworld (and every dimension) zoom seed: `BiomeManager.obfuscateSeed(worldSeed)`
    /// (`MinecraftServer`, `BiomeManager`), sampling the
    /// generator's `BiomeSource` (ServerLevel's `getUncachedNoiseBiome`,
    /// `ServerLevel`).
    pub fn for_seed(source: &'a BiomeSource, sampler: &'a Sampler, world_seed: i64) -> Self {
        Self::new(source, sampler, obfuscate_seed(world_seed))
    }

    /// The obfuscated biome zoom seed held by this manager.
    #[inline(always)]
    pub fn zoom_seed(&self) -> i64 {
        self.biome_zoom_seed
    }

    /// `BiomeManager.getBiome` (`BiomeManager`).
    pub fn get_biome(&self, x: i32, y: i32, z: i32) -> u16 {
        let (biome_x, biome_y, biome_z) = zoom_quart(self.biome_zoom_seed, x, y, z);
        self.source.get_noise_biome(biome_x, biome_y, biome_z, self.sampler)
    }

    /// The winning quart of the [`Self::get_biome`] zoom — the position
    /// `LevelReader.getNoiseBiome` then resolves in the chunk that owns it
    /// (`LevelReader`).
    pub fn zoom_quart(&self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        zoom_quart(self.biome_zoom_seed, x, y, z)
    }

    /// `BiomeManager.NoiseBiomeSource.getNoiseBiome(quartX, quartY, quartZ)`
    /// (`BiomeManager`) over the generator's `BiomeSource` — the
    /// uncached path `LevelReader.getUncachedNoiseBiome` takes for a quart
    /// column whose chunk is not loaded as BIOMES.
    pub fn get_noise_biome_at_quart(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.source.get_noise_biome(quart_x, quart_y, quart_z, self.sampler)
    }
}

/// `BiomeManager.obfuscateSeed` (`BiomeManager`):
/// Guava `Hashing.sha256().hashLong(seed).asLong()` — SHA-256 of the seed's
/// little-endian 8 bytes, then the first 8 digest bytes as a little-endian long
/// (https://guava.dev/releases/33.4.6-jre/api/docs/com/google/common/hash/HashCode.html).
pub fn obfuscate_seed(seed: i64) -> i64 {
    // `BiomeManager` keeps `biomeZoomSeed` from its constructor (`BiomeManager`). The port
    // reads it per lookup, so this thread-local memo stands in for that field with zero
    // cross-thread lock contention across 16+ worldgen workers and parallel spawning threads.
    thread_local! {
        static LAST_SEED: std::cell::Cell<Option<(i64, i64)>> = const { std::cell::Cell::new(None) };
    }
    if let Some((cached_seed, z)) = LAST_SEED.with(|c| c.get()) {
        if cached_seed == seed {
            return z;
        }
    }
    let hash = Sha256::digest(seed.to_le_bytes());
    let z = i64::from_le_bytes(hash[0..8].try_into().unwrap());
    LAST_SEED.with(|c| c.set(Some((seed, z))));
    z
}

/// The fiddle offsets of one lattice corner of the zoom: the hash half of `BiomeManager.getFiddledDistance`
/// (`BiomeManager`), which depends on the corner and the seed only.
#[inline]
fn corner_fiddles(seed: i64, x_random: i32, y_random: i32, z_random: i32) -> [f64; 3] {
    let mut rval = seed;
    rval = lcg_next(rval, x_random as i64);
    rval = lcg_next(rval, y_random as i64);
    rval = lcg_next(rval, z_random as i64);
    rval = lcg_next(rval, x_random as i64);
    rval = lcg_next(rval, y_random as i64);
    rval = lcg_next(rval, z_random as i64);
    let fiddle_x = get_fiddle(rval);
    rval = lcg_next(rval, seed);
    let fiddle_y = get_fiddle(rval);
    rval = lcg_next(rval, seed);
    let fiddle_z = get_fiddle(rval);
    [fiddle_x, fiddle_y, fiddle_z]
}


/// The corner fiddles of the last parent cell [`zoom_quart_memo`] used, keyed by (seed, parent cell),
/// plus cached `(dx + fx)^2` and `(dz + fz)^2` reused across vertical Y steps in the same `(x, z)` column.
#[derive(Clone, Copy)]
pub struct ZoomFiddleMemo {
    cell: Option<(i64, i32, i32, i32)>,
    xz_sub: u8,
    fx: [f64; 8],
    fy: [f64; 8],
    fz: [f64; 8],
    tx2: [f64; 8],
    tz2: [f64; 8],
}

impl Default for ZoomFiddleMemo {
    fn default() -> Self {
        Self {
            cell: None,
            xz_sub: u8::MAX,
            fx: [0.0; 8],
            fy: [0.0; 8],
            fz: [0.0; 8],
            tx2: [0.0; 8],
            tz2: [0.0; 8],
        }
    }
}

/// `BiomeManager.getFiddle` (`BiomeManager`).
#[inline(always)]
fn get_fiddle(rval: i64) -> f64 {
    // `Math.floorMod(rval >> 24, 1024)` — 1024 is a power of two.
    let uniform = ((rval >> 24) & 1023) as f64 / 1024.0;
    (uniform - 0.5) * 0.9
}

#[cfg(test)]
mod zoom_memo_tests {
    use super::*;

    /// `zoom_quart_memo` returns the same quart as `zoom_quart` for every block, with one memo reused across parent
    /// cells in the order the surface rules visit them (hits within a cell, misses at its edges), for several seeds.
    #[test]
    fn zoom_memo_matches_zoom_quart() {
        for seed in [0i64, 20260930, -7_123_456_789] {
            let mut memo = ZoomFiddleMemo::default();
            for x in -40..40 {
                for y in -70..70 {
                    for z in [-33, -2, 0, 5, 77] {
                        assert_eq!(
                            zoom_quart_memo(&mut memo, seed, x, y, z),
                            zoom_quart(seed, x, y, z),
                            "seed {seed} block {x} {y} {z}"
                        );
                    }
                }
            }
            // The surface walks each column downwards, so the memo also reuses the cell above (`step_y == -1` above).
            let mut memo = ZoomFiddleMemo::default();
            for x in [-9, 3] {
                for y in (-70..70).rev() {
                    for z in -20..20 {
                        assert_eq!(
                            zoom_quart_memo(&mut memo, seed, x, y, z),
                            zoom_quart(seed, x, y, z),
                            "descending seed {seed} block {x} {y} {z}"
                        );
                    }
                }
            }
        }
    }
}
