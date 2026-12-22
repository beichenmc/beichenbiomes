//! Block-state read micro-benchmark: `PalettedContainer::get` for each palette
//! kind and `BitStorage::get` for the widths the block container uses.
//!
//! Usage (from the workspace root):
//!   cargo run --release -p mc-world --example block_read_bench
//!
//! Random positions within one 16x16x16 section (the random-tick and collision
//! access pattern); prints the best-of-7 ns per read for each case.

use std::hint::black_box;
use std::time::Instant;

use mc_data::block::state_count;
use mc_world::bits::BitStorage;
use mc_world::container::{ContainerKind, PalettedContainer};

const READS: usize = 1 << 18;
const ROUNDS: usize = 7;

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// A block container holding `distinct` random state ids, spread over all 4096 cells.
fn container(distinct: usize, seed: &mut u64) -> PalettedContainer {
    let pool: Vec<u16> = (0..distinct)
        .map(|_| (xorshift(seed) as usize % state_count()) as u16)
        .collect();
    let mut c = PalettedContainer::new(ContainerKind::Blocks, pool[0]);
    for i in 0..4096usize {
        let v = pool[xorshift(seed) as usize % pool.len()];
        c.set(i & 15, (i >> 8) & 15, (i >> 4) & 15, v);
    }
    c
}

fn best_ns_per_read(mut f: impl FnMut() -> u64) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..ROUNDS {
        let t = Instant::now();
        black_box(f());
        best = best.min(t.elapsed().as_nanos() as f64 / READS as f64);
    }
    best
}

fn main() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let positions: Vec<(usize, usize, usize)> = (0..READS)
        .map(|_| {
            let i = xorshift(&mut seed) as usize & 4095;
            (i & 15, (i >> 8) & 15, (i >> 4) & 15)
        })
        .collect();
    let indices: Vec<usize> = positions.iter().map(|&(x, y, z)| ContainerKind::Blocks.index(x, y, z)).collect();

    for (name, distinct) in [("single", 1usize), ("linear(4)", 12), ("hash(6)", 40), ("global(15)", 300)] {
        let c = container(distinct, &mut seed);
        let ns = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &(x, y, z) in &positions {
                // `black_box` per read keeps LLVM from hoisting the (position-independent)
                // single-value read out of the loop.
                acc += black_box(&c).get(x, y, z) as u64;
            }
            acc
        });
        println!("container {name:<12} {ns:6.2} ns/read");
    }

    for bits in [4u8, 5, 6, 15] {
        let max = (1u32 << bits) - 1;
        let values: Vec<u32> = (0..4096).map(|_| (xorshift(&mut seed) as u32) & max).collect();
        let st = BitStorage::from_values(bits, &values);
        let ns = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &i in &indices {
                acc += black_box(&st).get(i) as u64;
            }
            acc
        });
        println!("bitstorage bits={bits:<2}   {ns:6.2} ns/read");
    }
}
