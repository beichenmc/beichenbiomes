//! OPT-10 bench: zlib level sweep over realistic wire + region payloads.
//!
//! Usage (pin to quiet cores, hold `bench.lock`):
//!   taskset -c 0-3 cargo run --release -p mc-world --example zlib_bench -- <region-dir> [max_chunks] [rounds]
//!
//! Payload sets (all preloaded into memory before timing):
//!   * `chunk-pkt`  — `LevelChunkWithLight` packet bodies of real chunks (wire).
//!   * `entity-syn` — SYNTHETIC entity-sync bursts (add_entity + metadata +
//!                    attributes + equipment records, 300–2400 B, over the
//!                    256 B threshold so they are actually deflated).
//!   * `region-nbt` — raw chunk NBT payloads read from the `.mca` files (disk).
//!
//! Levels are timed ABBA: each round runs the levels forward then reversed so
//! thermal / frequency drift cancels. Reports CPU µs/payload, MB/s of input,
//! total output bytes and the delta vs level 6.

use std::path::PathBuf;
use std::time::Instant;

use flate2::{Compress, Compression, FlushCompress, Status};
use mc_data::math::ChunkPos;
use mc_world::{encode_chunk_packet_body, ChunkStore, ReadScratch, RegionFile};

const LEVELS: [u32; 4] = [1, 2, 3, 6];

fn deflate(c: &mut Compress, body: &[u8], out: &mut Vec<u8>) {
    c.reset();
    out.clear();
    loop {
        let consumed = c.total_in() as usize;
        let st = c.compress_vec(&body[consumed..], out, FlushCompress::Finish).unwrap();
        if st == Status::StreamEnd {
            break;
        }
        out.reserve(out.capacity() / 2 + 1024);
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn varint(v: u32, out: &mut Vec<u8>) {
    let mut v = v;
    loop {
        if v < 0x80 {
            out.push(v as u8);
            return;
        }
        out.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
}

/// Synthetic entity-sync burst: `n` entities, each add_entity (id, uuid, type,
/// 3×f64, 3×i8 angles, data, 3×i16 velocity) + set_entity_data (index/type/value
/// triples) + attributes + equipment. Positions cluster like a real arena.
fn entity_burst(rng: &mut Rng, n: usize) -> Vec<u8> {
    let mut b = Vec::new();
    let (cx, cz) = (((rng.next() % 2000) as f64) - 1000.0, ((rng.next() % 2000) as f64) - 1000.0);
    for i in 0..n {
        let eid = 1000 + (rng.next() % 4000) as u32;
        varint(0x01, &mut b); // add_entity id
        varint(eid, &mut b);
        b.extend_from_slice(&rng.next().to_be_bytes()); // uuid (random)
        b.extend_from_slice(&rng.next().to_be_bytes());
        varint(((i % 5) * 13 + 2) as u32, &mut b); // entity type
        for c in [cx, 64.0 + (rng.next() % 40) as f64, cz] {
            let p = c + ((rng.next() % 4000) as f64) / 100.0;
            b.extend_from_slice(&p.to_be_bytes());
        }
        b.extend_from_slice(&[(rng.next() & 0xff) as u8, (rng.next() & 0xff) as u8, 0]);
        varint(0, &mut b);
        b.extend_from_slice(&[0u8; 6]); // velocity
        varint(0x5d, &mut b); // set_entity_data
        varint(eid, &mut b);
        for (idx, ty, val) in [(0u8, 0u32, 0u8), (6, 21, 0), (9, 3, 20), (15, 0, 1)] {
            b.push(idx);
            varint(ty, &mut b);
            b.push(val);
        }
        b.push(0xff);
        varint(0x7c, &mut b); // update_attributes
        varint(eid, &mut b);
        varint(2, &mut b);
        for name in ["minecraft:max_health", "minecraft:movement_speed"] {
            varint(name.len() as u32, &mut b);
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(&((rng.next() % 40) as f64).to_be_bytes());
            varint(0, &mut b);
        }
        varint(0x65, &mut b); // set_equipment
        varint(eid, &mut b);
        b.push(0);
        varint((rng.next() % 900) as u32, &mut b);
        varint(1, &mut b);
        b.extend_from_slice(&[0, 0]);
    }
    b
}

struct Set {
    name: &'static str,
    payloads: Vec<Vec<u8>>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(args.first().expect("region dir"));
    let max_chunks: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(400);
    let rounds: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);

    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|e| e == "mca").unwrap_or(false))
        .collect();
    files.sort();

    let mut store = ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD).expect("open store");
    let mut chunk_pkts = Vec::new();
    let mut region_nbt = Vec::new();
    let mut scratch = ReadScratch::new();
    let stride: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(7);
    let per_file = (max_chunks / files.len().max(1)).max(1);
    for f in &files {
        let stem = f.file_stem().unwrap().to_str().unwrap();
        let mut it = stem.split('.').skip(1);
        let (rx, rz): (i32, i32) = (it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap());
        let mut rf = RegionFile::open(f, &dir.join("c"), false).expect("open region");
        let mut taken = 0;
        // stride through the region so the sample is spread out, not one corner
        for k in (0..1024).step_by(stride) {
            if taken >= per_file {
                break;
            }
            let pos = ChunkPos { x: rx * 32 + (k % 32), z: rz * 32 + (k / 32) };
            if let Ok(Some(bytes)) = rf.read_chunk(pos, &mut scratch) {
                region_nbt.push(bytes.to_vec());
            } else {
                continue;
            }
            if let Ok(Some(chunk)) = store.load(pos) {
                let mut body = Vec::new();
                varint(0x2c, &mut body);
                body.extend_from_slice(&pos.x.to_be_bytes());
                body.extend_from_slice(&pos.z.to_be_bytes());
                encode_chunk_packet_body(&chunk, &mut body);
                chunk_pkts.push(body);
                taken += 1;
            }
        }
    }
    // Densest decile (largest raw size): terrain-heavy chunks, the worst case
    // for CPU and the closest this sample gets to a fully generated UHC map.
    let dense = |v: &Vec<Vec<u8>>| {
        let mut idx: Vec<usize> = (0..v.len()).collect();
        idx.sort_by_key(|&i| std::cmp::Reverse(v[i].len()));
        idx.truncate((v.len() / 10).max(1));
        idx.into_iter().map(|i| v[i].clone()).collect::<Vec<_>>()
    };
    let chunk_dense = dense(&chunk_pkts);
    let region_dense = dense(&region_nbt);
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let entity: Vec<Vec<u8>> = (0..400).map(|i| entity_burst(&mut rng, 4 + (i % 22))).collect();
    let sets = [
        Set { name: "chunk-pkt", payloads: chunk_pkts },
        Set { name: "entity-syn", payloads: entity },
        Set { name: "region-nbt", payloads: region_nbt },
        Set { name: "chunk-pkt-dense10", payloads: chunk_dense },
        Set { name: "region-nbt-dense10", payloads: region_dense },
    ];

    println!("levels {LEVELS:?}, {rounds} ABBA rounds, zlib-rs backend (flate2)");
    for set in &sets {
        let n = set.payloads.len();
        let in_bytes: usize = set.payloads.iter().map(Vec::len).sum();
        let mut ctx: Vec<Compress> = LEVELS.iter().map(|&l| Compress::new(Compression::new(l), true)).collect();
        let mut out = Vec::with_capacity(1 << 15); // NOT 1 MiB: zlib-rs cost scales with spare output capacity (~0.04 us/KiB), see zlib_floor
        let mut nanos = [0u128; LEVELS.len()];
        let mut best = [u128::MAX; LEVELS.len()];
        let mut out_bytes = [0usize; LEVELS.len()];
        // warmup
        for (i, c) in ctx.iter_mut().enumerate() {
            for p in set.payloads.iter().take(20) {
                deflate(c, p, &mut out);
            }
            let _ = i;
        }
        for _ in 0..rounds {
            let order: Vec<usize> = (0..LEVELS.len()).chain((0..LEVELS.len()).rev()).collect();
            for &i in &order {
                let mut total = 0usize;
                let t = Instant::now();
                for p in &set.payloads {
                    deflate(&mut ctx[i], p, &mut out);
                    total += out.len();
                }
                let ns = t.elapsed().as_nanos();
                nanos[i] += ns;
                best[i] = best[i].min(ns);
                out_bytes[i] = total;
            }
        }
        println!("\n== {} : {n} payloads, {:.0} B avg in, {:.1} KiB total", set.name, in_bytes as f64 / n as f64, in_bytes as f64 / 1024.0);
        println!("level | µs/payload (avg) | µs/payload (best) | MB/s in | out B/payload | size vs L6 | CPU vs L6");
        let l6 = LEVELS.iter().position(|&l| l == 6).unwrap();
        let avg = |i: usize| nanos[i] as f64 / (2 * rounds * n) as f64 / 1000.0;
        for (i, &l) in LEVELS.iter().enumerate() {
            println!(
                "{l:>5} | {:>16.2} | {:>17.2} | {:>7.1} | {:>13.0} | {:>+9.1}% | {:>+8.1}%",
                avg(i),
                best[i] as f64 / n as f64 / 1000.0,
                in_bytes as f64 / (best[i] as f64 / 1e9) / 1e6,
                out_bytes[i] as f64 / n as f64,
                (out_bytes[i] as f64 / out_bytes[l6] as f64 - 1.0) * 100.0,
                (avg(i) / avg(l6) - 1.0) * 100.0,
            );
        }
    }
}
