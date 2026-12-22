//! Vanilla 26.3 Nether AOT chunkgen parity and timing harness.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::{ChunkStatus, DecoBounds, DecoOrder, GenCache, GenDriver};
use sha2::{Digest, Sha256};

fn hash_chunk(out: &mc_worldgen::chunkgen::GeneratedChunk) -> [u8; 32] {
    let mut h = Sha256::new();
    let c = &out.chunk;
    h.update(out.spawn_biome.to_le_bytes());
    for i in 0..c.sections.section_count() {
        for raw in c.sections.section(i) {
            h.update(raw.to_le_bytes());
        }
        for biome in c.sections.biome_section(i) {
            h.update(biome.to_le_bytes());
        }
    }
    for &v in &c.sections.world_surface_wg {
        h.update(v.to_le_bytes());
    }
    for &v in &c.sections.ocean_floor_wg {
        h.update(v.to_le_bytes());
    }
    h.update((c.block_entities.len() as u64).to_le_bytes());
    h.update((c.entities.len() as u64).to_le_bytes());
    h.finalize().into()
}

fn run_nether_rect(seed: i64, rect: i32, threads: usize, compute_sha: bool) -> (f64, String, [u64; 12]) {
    let half = rect / 2;
    let x0 = -half;
    let x1 = x0 + rect - 1;
    let bounds = DecoBounds { x0: x0 - 1, x1: x1 + 1, z0: x0 - 1, z1: x1 + 1 };
    let cache = Arc::new(GenCache::new_with(seed, false, DecoOrder::PhaseOrdered { bounds }));
    let coords: Vec<ChunkPos> = (x0..=x1)
        .flat_map(|cz| (x0..=x1).map(move |cx| ChunkPos::new(cx, cz)))
        .collect();
    let total = coords.len();
    let hashes = std::sync::Mutex::new(if compute_sha { vec![[0u8; 32]; total] } else { Vec::new() });

    let t0 = Instant::now();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let coords_ref = &coords;
        let next_ref = &next;
        let hashes_ref = &hashes;
        for _ in 0..threads {
            let cache = cache.clone();
            scope.spawn(move || {
                let mut driver = GenDriver::new(cache, "nether", None, 0, 256);
                let mut local = Vec::new();
                loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let pos = coords_ref[idx];
                    let chunk = driver.generate(pos).unwrap_or_else(|e| panic!("nether {pos:?}: {e}"));
                    if compute_sha {
                        local.push((idx, hash_chunk(&chunk)));
                    }
                }
                if compute_sha {
                    let mut guard = hashes_ref.lock().unwrap();
                    for (idx, digest) in local {
                        guard[idx] = digest;
                    }
                }
            });
        }
    });
    let secs = t0.elapsed().as_secs_f64();

    let sha = if compute_sha {
        let guard = hashes.into_inner().unwrap();
        let mut h = Sha256::new();
        for digest in guard {
            h.update(digest);
        }
        format!("{:x}", h.finalize())
    } else {
        String::new()
    };

    let mut stage_ns = [0u64; 12];
    for s in ChunkStatus::ALL {
        stage_ns[s.index() as usize] = cache.stats.status_ns[s.index() as usize].load(Ordering::Relaxed);
    }
    (secs, sha, stage_ns)
}

#[test]
fn nether_aot_full_chunk_determinism() {
    let (_, sha_a, _) = run_nether_rect(332303982, 4, 1, true);
    let (_, sha_b, _) = run_nether_rect(332303982, 4, 2, true);
    assert_eq!(sha_a, sha_b);
}

#[test]
#[ignore = "parity and ABBA bench: run with --release --ignored --nocapture"]
fn nether_aot_bench_and_sha() {
    let mode = std::env::var("NETHER_MODE").unwrap_or_else(|_| "both".into());
    if mode == "sha" || mode == "both" {
        let rect: i32 = std::env::var("NETHER_SHA_RECT").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
        for seed in [332303982i64, 20261127, -123456789] {
            let (secs1, sha1, _) = run_nether_rect(seed, rect, 1, true);
            let (secs4, sha4, _) = run_nether_rect(seed, rect, 4, true);
            assert_eq!(sha1, sha4, "t=1 vs t=4 mismatch for seed {seed}");
            println!("SHA seed={seed} rect={rect}x{rect} ({} chunks): sha256={sha1} t1={secs1:.3}s t4={secs4:.3}s", rect * rect);
        }
    }
    if mode == "noise" || mode == "both" {
        let rect: i32 = std::env::var("NETHER_NOISE_RECT").ok().and_then(|v| v.parse().ok()).unwrap_or(24);
        let threads: usize = std::env::var("NETHER_BENCH_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let seed: i64 = std::env::var("NETHER_BENCH_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(332303982);
        let half = rect / 2;
        let coords: Vec<(i32, i32)> = (-half..-half + rect)
            .flat_map(|cz| (-half..-half + rect).map(move |cx| (cx, cz)))
            .collect();
        let total = coords.len();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let t0 = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..threads {
                let coords_ref = &coords;
                let next_ref = &next;
                scope.spawn(move || {
                    let rs = mc_worldgen::RandomState::create("minecraft:nether", seed);
                    let biomes = mc_worldgen::biome_source::BiomeSource::from_preset("nether");
                    loop {
                        let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let (cx, cz) = coords_ref[idx];
                        let proto = mc_worldgen::fill_from_noise(&rs, cx, cz, &biomes, 0, 256);
                        std::hint::black_box(proto);
                    }
                });
            }
        });
        let secs = t0.elapsed().as_secs_f64();
        println!("NOISE seed={seed} rect={rect}x{rect} ({total} chunks) threads={threads}: wall={secs:.4}s cps={:.2}", total as f64 / secs);
    }
    if mode == "bench" || mode == "both" {
        let rect: i32 = std::env::var("NETHER_BENCH_RECT").ok().and_then(|v| v.parse().ok()).unwrap_or(24);
        let threads: usize = std::env::var("NETHER_BENCH_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let seed: i64 = std::env::var("NETHER_BENCH_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(332303982);
        let n = (rect * rect) as f64;
        let (secs, _, stage_ns) = run_nether_rect(seed, rect, threads, false);
        println!("BENCH seed={seed} rect={rect}x{rect} ({} chunks) threads={threads}: wall={secs:.4}s cps={:.2}", rect * rect, n / secs);
        for s in ChunkStatus::ALL {
            let ns = stage_ns[s.index() as usize];
            if ns > 0 {
                println!("  stage {:>20}: {:.4}s", s.name(), ns as f64 / 1e9);
            }
        }
    }
}
