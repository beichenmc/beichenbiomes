//! Test/bench: load every chunk of one or more `.mca` files, time it, and
//! encode each chunk to a `ClientboundLevelChunkWithLightPacket` body.
//!
//! Usage:
//!   cargo run -p mc-world --example load_region -- <region-dir|file.mca>...
//! Defaults to the vanilla oracle overworld region dir when no args given.

use std::path::PathBuf;
use std::time::Instant;

use mc_data::math::ChunkPos;
use mc_world::{encode_chunk_packet_body, ChunkStore};

fn collect_files(args: &[String]) -> Vec<PathBuf> {
    if !args.is_empty() {
        let mut files = Vec::new();
        for a in args {
            let p = PathBuf::from(a);
            if p.is_dir() {
                let mut v: Vec<PathBuf> = std::fs::read_dir(&p)
                    .unwrap()
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().map(|e| e == "mca").unwrap_or(false))
                    .collect();
                v.sort();
                files.extend(v);
            } else {
                files.push(p);
            }
        }
        return files;
    }
    // Default: oracle overworld region dir (26.1 world layout).
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let oracle = here.join(
        "../../.vanilla/oracle/world/dimensions/minecraft/overworld/region",
    );
    let mut v: Vec<PathBuf> = std::fs::read_dir(&oracle)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|e| e == "mca").unwrap_or(false))
        .collect();
    v.sort();
    v
}

fn region_of(path: &PathBuf) -> Option<(i32, i32)> {
    // filename r.<rx>.<rz>.mca
    let stem = path.file_stem()?.to_str()?;
    let mut it = stem.split('.');
    if it.next()? != "r" {
        return None;
    }
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let files = collect_files(&args);
    if files.is_empty() {
        eprintln!("no .mca files found");
        std::process::exit(1);
    }

    let region_dir = files[0].parent().unwrap().to_path_buf();
    let mut store =
        ChunkStore::open(&region_dir, mc_world::chunk::HeightRange::OVERWORLD)
            .expect("open store");

    let mut total_chunks = 0usize;
    let mut total_load_nanos = 0u128;
    let mut total_encode_nanos = 0u128;
    let mut total_body_bytes = 0usize;
    let mut load_times: Vec<u128> = Vec::new();

    let t_all = Instant::now();
    for file in &files {
        let Some((rx, rz)) = region_of(file) else { continue };
        let mut local = 0usize;
        for lx in 0..32 {
            for lz in 0..32 {
                let pos = ChunkPos { x: rx * 32 + lx, z: rz * 32 + lz };
                let t0 = Instant::now();
                let chunk = store.load(pos).expect("load chunk");
                let Some(mut chunk) = chunk else { continue };
                total_load_nanos += t0.elapsed().as_nanos();
                load_times.push(t0.elapsed().as_nanos());
                let t1 = Instant::now();
                let mut body = Vec::new();
                encode_chunk_packet_body(&chunk, &mut body);
                total_encode_nanos += t1.elapsed().as_nanos();
                total_body_bytes += body.len();
                // Exercise the cache path too.
                let _ = chunk.packet_body();
                local += 1;
            }
        }
        println!("{}: {local} chunks", file.file_name().unwrap().to_str().unwrap());
        total_chunks += local;
    }
    let wall = t_all.elapsed();

    load_times.sort_unstable();
    let p50 = load_times.get(load_times.len() / 2).copied().unwrap_or(0);
    let p99 = load_times.get(load_times.len() * 99 / 100).copied().unwrap_or(0);
    println!("---");
    println!("chunks:            {total_chunks}");
    println!("wall:              {wall:?}");
    println!(
        "load/chunk:        {:.1} µs avg, {p50} ns p50, {p99} ns p99",
        total_load_nanos as f64 / total_chunks.max(1) as f64 / 1000.0
    );
    println!(
        "encode/chunk:      {:.1} µs avg",
        total_encode_nanos as f64 / total_chunks.max(1) as f64 / 1000.0
    );
    println!(
        "packet body avg:   {:.0} bytes",
        total_body_bytes as f64 / total_chunks.max(1) as f64
    );
}
