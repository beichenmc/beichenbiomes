//! `GameRng` — the server's *gameplay* randomness stream (SplitMix64).
//!
//! Everything that needs randomness but is **not** a port-exact vanilla
//! stream reads from here: loot rolls, mob-AI jitter, damage variance,
//! equipment rolls. Vanilla gives every entity/level its own
//! `RandomSource.create()` (entropy-seeded); the exact per-source stream is
//! not part of the port, so one seedable stream family is behaviourally
//! equivalent — and it makes a whole server reproducible when the host
//! injects a seed (testkit runs, determinism debugging).
//!
//! Seed plumbing: the host resolves one base seed (`Server.rng_seed`,
//! entropy when unset) and hands out [`GameRng::stream`]`(base, n)` for
//! acquisition `n`. Streams are statistically independent and replay
//! exactly for a given `(base, n)`.
//!
//! `impl rand::RngCore` so every `rand::Rng` method (`random`,
//! `random_range`, `random_bool`, …) works on it, and so it plugs into the
//! loot / rules APIs that are generic over `rand::Rng`.

use rand::RngCore;

/// `SplitMix64` finalizer (Steele et al. 2014) — used both as the mixing
/// function for stream derivation and as the generator step itself.
#[inline]
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Seedable gameplay RNG. `Clone` + `Copy`-cheap state; never shared across
/// threads (each tick-thread acquisition gets its own stream).
#[derive(Clone, Debug)]
pub struct GameRng {
    state: u64,
}

impl GameRng {
    /// Entropy-seeded (production default — mirrors the vanilla
    /// `RandomSource.create()` convention).
    pub fn entropy() -> Self {
        Self::from_seed(rand::random())
    }

    /// Exact stream for `seed`.
    pub fn from_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Independent stream `index` of `base`. Acquisition `index` of the
    /// same base always yields the same stream, and different indices are
    /// decorrelated (the index is mixed through the finalizer and one
    /// output is discarded, so neighbouring indices don't share prefixes).
    pub fn stream(base: u64, index: u64) -> Self {
        let mut s = Self::from_seed(base ^ mix64(index.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
        // The discarded warm-up output is stream derivation, not a
        // draw: keep it off the trace (see `draw_trace`).
        #[cfg(feature = "draw-trace")]
        let _suppressed = crate::draw_trace::suppress();
        let _ = s.next_u64();
        s
    }

    /// Next 64 bits.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let value = mix64(self.state);
        // Every derived draw (`next_f32`, `rand` methods, …) funnels
        // through here, so under `draw-trace` each raw `u64` is one
        // `game` record — replayable, and invisible in production.
        #[cfg(feature = "draw-trace")]
        crate::draw_trace::draw_for("game", "u64", value);
        value
    }

    /// Next 32 bits (high half of the next draw).
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform `f32` in `[0,1)` (`RandomSource.nextFloat`) — top 24 bits,
    /// exactly representable.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 * (1.0 / (1u32 << 24) as f32)
    }

    /// Uniform `f64` in `[0,1)` (`RandomSource.nextDouble`) — top 53 bits.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// `RandomSource.nextBoolean` (`XoroshiroRandomSource.nextBoolean`): the
    /// low bit of `nextLong`.
    #[inline]
    pub fn next_boolean(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }

    /// Uniform `i32` in `[0, bound)` (`RandomSource.nextInt(bound)`,
    /// Lemire's unbiased reduction); `bound <= 0` → 0 (vanilla guard).
    pub fn next_int(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        let bound = bound as u64;
        let mut x = self.next_u64();
        let mut m = (x as u128).wrapping_mul(bound as u128);
        let mut low = m as u64;
        if low < bound {
            // Threshold for the rejection zone (`2^64 % bound`).
            let threshold = bound.wrapping_neg() % bound;
            while low < threshold {
                x = self.next_u64();
                m = (x as u128).wrapping_mul(bound as u128);
                low = m as u64;
            }
        }
        (m >> 64) as i32
    }
}

impl RngCore for GameRng {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        GameRng::next_u32(self)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        GameRng::next_u64(self)
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        let mut chunks = dst.chunks_exact_mut(8);
        for c in &mut chunks {
            c.copy_from_slice(&self.next_u64().to_le_bytes());
        }
        let rem = chunks.into_remainder();
        if !rem.is_empty() {
            let bytes = self.next_u64().to_le_bytes();
            rem.copy_from_slice(&bytes[..rem.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    #[test]
    fn same_seed_same_stream() {
        let mut a = GameRng::from_seed(42);
        let mut b = GameRng::from_seed(42);
        for _ in 0..64 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn streams_differ_across_indices() {
        let mut a = GameRng::stream(7, 0);
        let mut b = GameRng::stream(7, 1);
        let mut c = GameRng::stream(8, 0);
        assert_ne!(a.next_u64(), b.next_u64());
        assert_ne!(GameRng::stream(7, 0).next_u64(), c.next_u64());
    }

    #[test]
    fn range_is_in_bounds() {
        let mut r = GameRng::from_seed(1);
        for _ in 0..1000 {
            let v: f32 = r.random();
            assert!((0.0..1.0).contains(&v));
            let n = r.random_range(0..7);
            assert!((0..7).contains(&n));
        }
    }
}
