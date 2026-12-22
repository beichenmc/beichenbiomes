//! `get_base_height` must not depend on the order columns are queried in.
//!
//! Vanilla builds a fresh `NoiseChunk` for every `iterateNoiseColumn` call
//! (`NoiseBasedChunkGenerator`), so one column's height is a
//! function of that column alone. Each pass therefore runs on its own
//! `RandomState`: the port keeps per-chunk state inside `RandomState`, so
//! reusing one would replay the first pass's cached state in the second.

use mc_worldgen::feature::blocks::HeightmapType;
use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::{ChunkGeneratorAccess, HeightAccessor};

const SEED: i64 = 20260930;
/// Chunk positions spread across the map; the aquifer scan window differs
/// per origin, so the set covers several terrain shapes.
const CHUNKS: [(i32, i32); 5] = [(0, 0), (-7, 3), (40, -22), (-130, 85), (311, -204)];
/// Overworld min Y -64, height 384 (same accessor as `tests/structures.rs`).
const OVERWORLD_ACCESSOR: HeightAccessor = HeightAccessor {
    min_y: -64,
    height: 384,
};

fn chunk_columns(cx: i32, cz: i32) -> Vec<(i32, i32)> {
    (0..16)
        .flat_map(|z| (0..16).map(move |x| (cx * 16 + x, cz * 16 + z)))
        .collect()
}

#[test]
fn base_height_does_not_depend_on_query_order() {
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let ty = HeightmapType::WorldSurfaceWg;
    let mut differing = Vec::new();
    let mut total = 0;
    for (cx, cz) in CHUNKS {
        let columns = chunk_columns(cx, cz);
        let mut forward_rs = RandomState::create("minecraft:overworld", SEED);
        let forward: Vec<_> = columns
            .iter()
            .map(|&(x, z)| generator.get_base_height(x, z, ty, &OVERWORLD_ACCESSOR, &mut forward_rs))
            .collect();
        let mut reverse_rs = RandomState::create("minecraft:overworld", SEED);
        let mut reverse = vec![0; columns.len()];
        for (i, &(x, z)) in columns.iter().enumerate().rev() {
            reverse[i] = generator.get_base_height(x, z, ty, &OVERWORLD_ACCESSOR, &mut reverse_rs);
        }
        total += columns.len();
        differing.extend(
            columns
                .iter()
                .enumerate()
                .filter(|(i, _)| forward[*i] != reverse[*i])
                .map(|(i, &(x, z))| {
                    format!(
                        "chunk ({cx},{cz}) column ({x},{z}): forward {} reverse {}",
                        forward[i], reverse[i]
                    )
                }),
        );
    }
    assert!(
        differing.is_empty(),
        "{} of {total} columns depend on query order:\n{}",
        differing.len(),
        differing.join("\n")
    );
}

/// Vanilla `Aquifer`: a column's aquifer window is its own block
/// box, not the enclosing chunk's, and the surface scan covers that window.
#[test]
fn column_aquifer_window_is_the_queried_column() {
    use mc_worldgen::aquifer::{AquiferGrid, SampleVolume};
    // x=7: gridX(2)=0 .. gridX(10)+1=1. z=-3: gridZ(-8)=-1 .. gridZ(-8)... +1=0.
    // y: gridY(-63)-1=-7 .. gridY(320)+1=27.
    let column = SampleVolume::column(7, -3, -64, 384).aquifer_grid();
    assert_eq!(
        column,
        AquiferGrid { min_x: 0, max_x: 1, min_y: -7, max_y: 27, min_z: -1, max_z: 0 }
    );
    // The enclosing chunk (0, -1) widens x to -1..=1 for the same sample offset.
    let chunk = SampleVolume::chunk(0, -1, -64, 384).aquifer_grid();
    assert_eq!((chunk.min_x, chunk.max_x), (-1, 1));
    // maxSurfaceLevel scan: fromGridX(0,0)=0 .. fromGridX(1,9)=25, fromGridZ(-1,0)=-16 .. fromGridZ(0,9)=9.
    assert_eq!(column.surface_scan_bounds(), [0, -16, 25, 9]);
    assert_eq!(SampleVolume::column(7, -3, -64, 384).height(), 384);
}

/// Perf probe, run with `--ignored --nocapture`. Two patterns: all 256 columns
/// of one chunk (the cache-friendly case), and one column in each of 200
/// distinct chunks (the chunkgen pattern).
#[test]
#[ignore = "perf probe; run with --ignored --nocapture"]
fn base_height_perf() {
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let ty = HeightmapType::WorldSurfaceWg;

    let mut rs = RandomState::create("minecraft:overworld", SEED);
    let columns = chunk_columns(0, 0);
    let start = std::time::Instant::now();
    let mut sum: i64 = 0;
    for &(x, z) in &columns {
        sum += generator.get_base_height(x, z, ty, &OVERWORLD_ACCESSOR, &mut rs) as i64;
    }
    let one_chunk = start.elapsed();
    println!(
        "PERF one-chunk 256 columns: {:.3} ms/call (sum {sum})",
        one_chunk.as_secs_f64() * 1e3 / columns.len() as f64
    );

    let mut rs = RandomState::create("minecraft:overworld", SEED);
    let start = std::time::Instant::now();
    let mut sum: i64 = 0;
    for i in 0..200 {
        let (x, z) = (8 + 16 * i, 8 + 16 * ((i * 5) % 13));
        sum += generator.get_base_height(x, z, ty, &OVERWORLD_ACCESSOR, &mut rs) as i64;
    }
    let distinct = start.elapsed();
    println!(
        "PERF 200 distinct chunks: {:.3} ms/call (sum {sum})",
        distinct.as_secs_f64() * 1e3 / 200.0
    );
}
