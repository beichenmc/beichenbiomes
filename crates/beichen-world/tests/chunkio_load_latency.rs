//! Load-latency bench for the `ChunkIo` worker queue (chunk-loading audit
//! 5.3): how long a player chunk load waits when the same worker is buried
//! in a save storm (autosave/pregen shape) with periodic flushes.
//!
//! Not a gate test — it measures wall time, so it is `#[ignore]`d and run
//! by hand before and after a queue change on the same box:
//!
//! ```sh
//! cargo test -p beichen-world --test chunkio_load_latency \
//!     --release -- --ignored --nocapture
//! ```
//!
//! The world is pre-populated so every `Load` is a real region read, and
//! the storm's `SaveOwned`s are ~40 KiB chunks (the unload/pregen path —
//! the worker encodes them itself). A writer thread keeps the worker
//! saturated while the main thread issues one load every ~5 ms and records
//! send→response latency, so a paired p50/p99 and saves/s comparison is
//! meaningful.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beichen_world::chunkio::{ChunkIo, IoResp};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, ChunkStore};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("beichen-iobench-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// One chunk whose NBT stays chunky: a deterministic palette spread over
/// eight sections so a `SaveOwned` encode + write costs what a real save
/// costs.
fn fat_chunk(pos: ChunkPos) -> Chunk {
    let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
    let mut id = 1u32;
    for sy in 0..8 {
        for z in 0..16 {
            for x in 0..16 {
                id = id.wrapping_mul(1103515245).wrapping_add(12345);
                let state = BlockState::from_id((1 + (id >> 16) % 40) as u16).unwrap_or(BlockState::AIR);
                chunk.set_block(
                    BlockPos { x: pos.x * 16 + x, y: sy * 16 + 8, z: pos.z * 16 + z },
                    state,
                );
            }
        }
    }
    chunk
}

const LOAD_POSITIONS: usize = 24; // player loads: chunks x=0..24, z=0
const STORM_SAVES: usize = 600;
const MEASURED_LOADS: usize = 60;

#[test]
#[ignore]
fn load_latency_under_save_storm() {
    let dir = temp_dir("storm");
    let range = HeightRange::OVERWORLD;

    // Pre-populate the region so every player load is a real disk read.
    std::fs::create_dir_all(dir.join("region")).unwrap();
    {
        let mut store = ChunkStore::open(&dir, range).unwrap();
        for i in 0..LOAD_POSITIONS {
            let pos = ChunkPos::new(i as i32, 0);
            let mut chunk = Chunk::new(pos, range);
            chunk.set_block(
                BlockPos { x: pos.x * 16 + 4, y: 64, z: pos.z * 16 + 4 },
                BlockState::from_id(1).unwrap(),
            );
            store.save(&mut chunk).unwrap();
        }
        store.flush().unwrap();
    }

    // One worker → one FIFO; the storm shares its region-partitioned queue
    // with the loads' regions only through the worker itself.
    let io = Arc::new(ChunkIo::spawn(dir.clone(), 1, range));

    // Warm the worker (thread up, world layout resolved).
    io.load(ChunkPos::new(0, 0), false);
    let deadline = Instant::now() + Duration::from_secs(10);
    while io.drain().is_empty() && Instant::now() < deadline {
        std::thread::yield_now();
    }

    // Storm writer: STORM_SAVES SaveOwned's plus a Flush every 100 —
    // autosave/pregen shape. Chunks are pre-built so the worker's queue
    // floods instantly (an unload sweep queues every dirty chunk in one
    // tick too); under a single FIFO every measured load lands behind the
    // whole remaining backlog.
    let storm_pos = |i: usize| ChunkPos::new(64 + (i % 8) as i32, (i / 8) as i32);
    let storm_chunks: Vec<Chunk> = (0..STORM_SAVES).map(|i| fat_chunk(storm_pos(i))).collect();
    let writer = {
        let io = Arc::clone(&io);
        std::thread::spawn(move || {
            for (i, chunk) in storm_chunks.iter().enumerate() {
                // Save positions live in neighbouring regions (x >= 32) so
                // the loads' region file stays read-dominated but the
                // *queue* is shared — the head-of-line stall we measure.
                io.save_owned(storm_pos(i), Box::new(chunk.clone()));
                if i % 100 == 99 {
                    io.flush();
                }
            }
        })
    };

    // Reader: one load every ~8 ms while the storm drains, timing send →
    // response. Responses share one channel, so drain them here.
    let mut sent_load: VecDeque<(ChunkPos, Instant)> = VecDeque::new();
    let mut load_lat: Vec<Duration> = Vec::new();
    let mut saved_resp = 0usize;
    let mut flushed_resp = 0usize;
    let storm_start = Instant::now();
    while load_lat.len() < MEASURED_LOADS && saved_resp < STORM_SAVES {
        let pos = ChunkPos::new((load_lat.len() % LOAD_POSITIONS) as i32, 0);
        io.load(pos, false);
        sent_load.push_back((pos, Instant::now()));
        let deadline = Instant::now() + Duration::from_millis(8);
        while Instant::now() < deadline {
            for resp in io.drain() {
                match resp {
                    IoResp::Saved { .. } => saved_resp += 1,
                    IoResp::Flushed => flushed_resp += 1,
                    IoResp::Loaded { pos, .. } => {
                        if let Some(k) = sent_load.iter().position(|(lp, _)| *lp == pos) {
                            let (_, at) = sent_load.remove(k).unwrap();
                            load_lat.push(at.elapsed());
                        }
                    }
                    _ => {}
                }
            }
            std::thread::yield_now();
        }
    }
    let storm_wall = storm_start.elapsed();
    // Drain the rest so the storm total (saves/s) is honest.
    let drain_deadline = Instant::now() + Duration::from_secs(300);
    while saved_resp < STORM_SAVES && Instant::now() < drain_deadline {
        for resp in io.drain() {
            match resp {
                IoResp::Saved { .. } => saved_resp += 1,
                IoResp::Loaded { pos, .. } => {
                    if let Some(k) = sent_load.iter().position(|(lp, _)| *lp == pos) {
                        let (_, at) = sent_load.remove(k).unwrap();
                        load_lat.push(at.elapsed());
                    }
                }
                _ => {}
            }
        }
        std::thread::yield_now();
    }
    let storm_total = storm_start.elapsed();
    writer.join().unwrap();
    match Arc::try_unwrap(io) {
        Ok(io) => io.shutdown(),
        Err(_) => panic!("writer joined; sole owner"),
    }

    load_lat.sort();
    let measured = load_lat.len().min(MEASURED_LOADS);
    let lat = &load_lat[..measured];
    let pct = |p: f64| lat[((lat.len() as f64 * p) as usize).min(lat.len() - 1)];
    let saves_per_s = saved_resp as f64 / storm_total.as_secs_f64();
    println!("=== chunkio load latency under save storm ===");
    println!(
        "measured loads: {measured}  saves answered: {saved_resp}  flushes: {flushed_resp}"
    );
    println!(
        "load latency  p50 {:>8?}  p90 {:>8?}  p99 {:>8?}  max {:>8?}",
        pct(0.50),
        pct(0.90),
        pct(0.99),
        lat.last().unwrap()
    );
    println!("storm: {STORM_SAVES} saves in {storm_wall:?} ({saves_per_s:.1} saves/s)");
    std::fs::remove_dir_all(&dir).ok();
}
