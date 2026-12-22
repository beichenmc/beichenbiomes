//! Light-init benchmark + optional vanilla ground-truth comparison.
//!
//! Usage:
//!   light_bench <world-dir> [--compare N]
//!
//! Loads every chunk of `<world-dir>` (any of `region/`,
//! `dimensions/minecraft/overworld/region/` or a bare region dir via
//! `ChunkStore::open`), then for each chunk measures:
//!   - `initialize_chunk` + drain-to-fixpoint cost, FRESH mode (stored
//!     layers discarded, `has_stored_light = false` — the worldgen path),
//!   - the same with stored layers retained (`has_stored_light = true`).
//! Prints avg µs/chunk for both modes.
//!
//! `--compare N`: after the fresh pass, diff the recomputed light against
//! the vanilla-stored `SkyLight`/`BlockLight` nibble arrays for the first N
//! chunks that had them (sampled evenly across the region set), reporting
//! per-chunk and overall nibble match %.

use rustc_hash::FxHashMap as HashMap;
use std::path::PathBuf;
use std::time::Instant;

use mc_data::math::ChunkPos;
use mc_world::{Chunk, ChunkStore, LevelLightEngine, SectionLight};
use mc_world::light::LightWorld;

struct World {
    chunks: HashMap<(i32, i32), Chunk>,
}

impl LightWorld for World {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&(pos.x, pos.z))
    }
    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&(pos.x, pos.z))
    }
}

/// Snapshot of a chunk's two light-layer arrays (for restore/compare).
type LightSnapshot = Box<[SectionLight]>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = args.get(1).map(PathBuf::from).unwrap_or_else(|| {
        eprintln!("usage: light_bench <world-dir> [--compare N]");
        std::process::exit(2);
    });
    let compare_n: usize = args
        .windows(2)
        .find(|w| w[0] == "--compare")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(0);

    // ---- Load every chunk -------------------------------------------------
    let mut store =
        ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD)
            .expect("open world dir");
    let region_dir = store.region_dir().to_path_buf();
    let mut positions: Vec<ChunkPos> = Vec::new();
    for entry in std::fs::read_dir(&region_dir).expect("read region dir") {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        if let Some(rest) = name.strip_prefix("r.").and_then(|r| r.strip_suffix(".mca")) {
            let mut it = rest.split('.');
            let (Some(Ok(rx)), Some(Ok(rz))) = (it.next().map(|s| s.parse::<i32>()), it.next().map(|s| s.parse::<i32>())) else { continue };
            for cx in rx * 32..rx * 32 + 32 {
                for cz in rz * 32..rz * 32 + 32 {
                    positions.push(ChunkPos { x: cx, z: cz });
                }
            }
        }
    }
    positions.sort_by_key(|p| (p.x, p.z));

    let mut world = World { chunks: HashMap::default() };
    let mut stored_light: HashMap<(i32, i32), LightSnapshot> = HashMap::default();
    let mut n_loaded = 0usize;
    for pos in &positions {
        match store.load(*pos) {
            Ok(Some(chunk)) => {
                stored_light.insert((pos.x, pos.z), chunk.light.clone());
                world.chunks.insert((pos.x, pos.z), chunk);
                n_loaded += 1;
            }
            Ok(None) => {}
            Err(e) => eprintln!("load {:?}: {e}", pos),
        }
    }
    println!("loaded {n_loaded} chunks from {}", region_dir.display());
    if n_loaded == 0 {
        return;
    }

    // Helper: reset every chunk's light arrays (fresh-recompute mode).
    let clear_light = |world: &mut World| {
        for c in world.chunks.values_mut() {
            let n = c.range.light_sections();
            c.light = (0..n)
                .map(|_| SectionLight::default())
                .collect::<Box<[SectionLight]>>();
        }
    };

    // ================= FRESH (worldgen-equivalent) =========================
    clear_light(&mut world);
    let mut engine = LevelLightEngine::new(true, true);
    let mut keys: Vec<(i32, i32)> = world.chunks.keys().copied().collect();
    keys.sort();

    let t0 = Instant::now();
    let mut total_updates = 0usize;
    for &(x, z) in &keys {
        engine.initialize_chunk(&mut world, ChunkPos { x, z }, false);
        loop {
            let n = engine.run_updates(&mut world);
            total_updates += n;
            if n == 0 {
                break;
            }
        }
    }
    let fresh_us = t0.elapsed().as_micros() as f64 / n_loaded as f64;
    println!("fresh init:   {fresh_us:9.1} us/chunk  ({total_updates} propagation steps)");

    // ================= COMPARE vs stored ==================================
    if compare_n > 0 {
        // Evenly spaced sample of chunks that had stored light.
        let mut sample: Vec<(i32, i32)> = keys
            .iter()
            .copied()
            .filter(|k| {
                stored_light
                    .get(k)
                    .is_some_and(|l| l.iter().any(|s| s.sky.exists() || s.block.exists()))
            })
            .collect();
        let stride = (sample.len() / compare_n.min(sample.len()).max(1)).max(1);
        sample = sample.into_iter().step_by(stride).take(compare_n).collect();
        println!("comparing {} sampled chunks against vanilla stored light", sample.len());

        let mut total_nib = 0u64;
        let mut match_nib = 0u64;
        for k in &sample {
            let orig = &stored_light[k];
            let new = &world.chunks[k].light;
            let (mut cn, mut cm) = (0u64, 0u64);
            for i in 0..mc_world::LIGHT_SECTIONS {
                for (o, n) in [(&orig[i].sky, &new[i].sky), (&orig[i].block, &new[i].block)] {
                    if !o.exists() {
                        continue; // vanilla had no array here — nothing to diff
                    }
                    for idx in 0..4096usize {
                        cn += 1;
                        if o.get_index(idx) == n.get_index(idx) {
                            cm += 1;
                        }
                    }
                }
            }
            println!("  chunk {k:?}: {cm}/{cn} nibbles match ({:.2}%)", 100.0 * cm as f64 / cn.max(1) as f64);
            total_nib += cn;
            match_nib += cm;
        }
        println!(
            "overall: {match_nib}/{total_nib} nibbles match ({:.4}%)",
            100.0 * match_nib as f64 / total_nib.max(1) as f64
        );
    }

    // ================= STORED (load-from-disk) ============================
    // Restore vanilla light, then initialize as a stored-light load.
    for (k, c) in world.chunks.iter_mut() {
        if let Some(l) = stored_light.get(k) {
            c.light = l.clone();
        }
    }
    let mut engine = LevelLightEngine::new(true, true);
    let t0 = Instant::now();
    for &(x, z) in &keys {
        let lit = world.chunks[&(x, z)].light_correct;
        engine.initialize_chunk(&mut world, ChunkPos { x, z }, lit);
        loop {
            let n = engine.run_updates(&mut world);
            if n == 0 {
                break;
            }
        }
    }
    let stored_us = t0.elapsed().as_micros() as f64 / n_loaded as f64;
    println!("stored init:  {stored_us:9.1} us/chunk");
}
