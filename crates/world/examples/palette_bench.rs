//! Micro-benchmark for `BitStorage::get`, `PalettedContainer::get`, and `Section::get_block`
//! across realistic 0/4/5/6/8/15-bit sections in both random and sequential access patterns.

use std::hint::black_box;
use std::time::Instant;

use mc_data::block::{BlockState, state_count};
use mc_world::bits::BitStorage;
use mc_world::container::{ContainerKind, PalettedContainer};
use mc_world::section::Section;

const READS: usize = 1 << 18;
const ROUNDS: usize = 7;

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn make_section(distinct: usize, seed: &mut u64) -> Section {
    let pool: Vec<u16> = (0..distinct)
        .map(|_| (xorshift(seed) as usize % state_count()) as u16)
        .collect();
    let mut states = PalettedContainer::new(ContainerKind::Blocks, pool[0]);
    if distinct > 1 {
        for i in 0..4096usize {
            let v = pool[xorshift(seed) as usize % pool.len()];
            states.set(i & 15, (i >> 8) & 15, (i >> 4) & 15, v);
        }
    }
    Section::new(states, PalettedContainer::new(ContainerKind::Biomes, 0))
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
    let rand_pos: Vec<(usize, usize, usize)> = (0..READS)
        .map(|_| {
            let i = xorshift(&mut seed) as usize & 4095;
            (i & 15, (i >> 8) & 15, (i >> 4) & 15)
        })
        .collect();
    let seq_pos: Vec<(usize, usize, usize)> = (0..READS)
        .map(|i| {
            let k = i & 4095;
            (k & 15, (k >> 8) & 15, (k >> 4) & 15)
        })
        .collect();
    let rand_idx: Vec<usize> = rand_pos.iter().map(|&(x, y, z)| ((y << 4) | z) << 4 | x).collect();
    let seq_idx: Vec<usize> = seq_pos.iter().map(|&(x, y, z)| ((y << 4) | z) << 4 | x).collect();

    println!(
        "sizeof BitStorage={} PalettedContainer={} Section={}",
        std::mem::size_of::<BitStorage>(),
        std::mem::size_of::<PalettedContainer>(),
        std::mem::size_of::<Section>(),
    );

    for (name, distinct) in [
        ("single(0)", 1usize),
        ("linear(4)", 12),
        ("hash(5)", 24),
        ("hash(6)", 48),
        ("hash(8)", 200),
        ("global(15)", 300),
    ] {
        let sec = make_section(distinct, &mut seed);
        let c = &sec.states;
        let c_rand = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &(x, y, z) in &rand_pos {
                acc += black_box(c).get(x, y, z) as u64;
            }
            acc
        });
        let c_seq = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &(x, y, z) in &seq_pos {
                acc += black_box(c).get(x, y, z) as u64;
            }
            acc
        });
        let s_rand = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &(x, y, z) in &rand_pos {
                acc += black_box(&sec).get_block(x, y, z).0 as u64;
            }
            acc
        });
        let s_seq = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &(x, y, z) in &seq_pos {
                acc += black_box(&sec).get_block(x, y, z).0 as u64;
            }
            acc
        });
        println!("container.get     {name:<11} rand={c_rand:5.2} ns  seq={c_seq:5.2} ns");
        println!("section.get_block {name:<11} rand={s_rand:5.2} ns  seq={s_seq:5.2} ns");
    }

    // Mixed realistic 16-section workload (varying widths)
    let mix_counts = [1, 1, 1, 1, 1, 1, 12, 12, 12, 12, 12, 24, 24, 48, 96, 200];
    let mixed: Vec<Section> = mix_counts.iter().map(|&d| make_section(d, &mut seed)).collect();
    let sec_sel: Vec<usize> = (0..READS).map(|_| (xorshift(&mut seed) as usize) & 15).collect();
    let ns_mix = best_ns_per_read(|| {
        let mut acc = 0u64;
        for i in 0..READS {
            let (x, y, z) = rand_pos[i];
            let s = &mixed[sec_sel[i]];
            acc += black_box(s).get_block(x, y, z).0 as u64;
        }
        acc
    });
    println!("section.get_block mixed-16    rand={ns_mix:5.2} ns");

    for bits in [4u8, 5, 6, 8, 15] {
        let max = (1u32 << bits) - 1;
        let values: Vec<u32> = (0..4096).map(|_| (xorshift(&mut seed) as u32) & max).collect();
        let st = BitStorage::from_values(bits, &values);
        let ns_rand = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &i in &rand_idx {
                acc += black_box(&st).get(i) as u64;
            }
            acc
        });
        let ns_seq = best_ns_per_read(|| {
            let mut acc = 0u64;
            for &i in &seq_idx {
                acc += black_box(&st).get(i) as u64;
            }
            acc
        });
        println!("bitstorage.get    bits={bits:<2}     rand={ns_rand:5.2} ns  seq={ns_seq:5.2} ns");
    }
    let _ = BlockState::AIR;
}
