//! Save-stage microprofile on a frozen region corpus (run a release build).
//! Usage: save_profile <world-or-region-dir> [repetitions, default 5].
//! Loading and identity checks are outside the timed stages.
use std::hint::black_box;
use std::io::Write;
use std::time::{Duration, Instant};

use flate2::{Compression, write::ZlibEncoder};
use mc_data::math::ChunkPos;
use mc_world::{ChunkStore, chunk::HeightRange};

fn main() {
    let dir = std::env::args().nth(1).expect("world directory");
    let reps: usize = std::env::args().nth(2).map(|v| v.parse().unwrap()).unwrap_or(5);
    assert!(reps > 0);
    let mut store = ChunkStore::open(dir, HeightRange::OVERWORLD).unwrap();
    let mut chunks = Vec::new();
    'regions: for rz in -2..2 {
        for rx in -2..2 {
            for z in 0..32 {
                for x in 0..32 {
                    if let Some(chunk) = store.load(ChunkPos::new(rx * 32 + x, rz * 32 + z)).unwrap() {
                        chunks.push(chunk);
                        if chunks.len() == 400 { break 'regions; }
                    }
                }
            }
        }
    }
    assert!(!chunks.is_empty(), "corpus has no chunks in the scanned region range");
    let mut elapsed = [Duration::ZERO; 4];
    let mut reused = ZlibEncoder::new(Vec::new(), Compression::default());
    let mut bytes = 0;
    for _ in 0..reps {
        for chunk in &chunks {
            let t = Instant::now();
            let tag = mc_world::chunk_to_nbt(black_box(chunk));
            elapsed[0] += t.elapsed();
            let mut raw = Vec::with_capacity(64 * 1024);
            let t = Instant::now();
            mc_nbt::write_named("", black_box(&tag), &mut raw).unwrap();
            elapsed[1] += t.elapsed();
            let t = Instant::now();
            let mut fresh = ZlibEncoder::new(Vec::new(), Compression::default());
            fresh.write_all(black_box(&raw)).unwrap();
            let fresh = fresh.finish().unwrap();
            elapsed[2] += t.elapsed();
            let t = Instant::now();
            reused.write_all(black_box(&raw)).unwrap();
            let reused_bytes = reused.reset(Vec::new()).unwrap();
            elapsed[3] += t.elapsed();
            assert_eq!(fresh, reused_bytes, "reset changed compressed bytes");
            bytes += fresh.len();
            black_box(tag);
        }
    }
    let count = chunks.len() * reps;
    println!("chunks={} repetitions={} compressed_bytes_per_chunk={}", chunks.len(), reps, bytes / count);
    for (label, time) in ["chunk_to_nbt", "write_named", "zlib_fresh_l6", "zlib_reset_l6"].into_iter().zip(elapsed) {
        println!("{label}: {:.6} ms/chunk", time.as_secs_f64() * 1000.0 / count as f64);
    }
}
