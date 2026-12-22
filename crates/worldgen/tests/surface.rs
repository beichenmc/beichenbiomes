//! W5 surface checks.
//!
//! The bit-exact comparison against vanilla generated worlds is
//! `cargo xtask worldgen-diff --stage surface`. These tests cover the parts a
//! fixture can pin down without a reference world:
//!
//! * the BIOMES status palette (`ProtoChunkSections::fill_biomes_from_noise` +
//!   `get_noise_biome`) agrees with the biome probe fixtures and with a fresh
//!   biome source replayed in the vanilla query order;
//! * every committed `surface_rule` document parses and compiles.

use mc_worldgen::{biome_name, noise_settings_ids, sample_points, BiomeSource, RandomState, Sampler};
use serde_json::Value;

const SEEDS: [i64; 4] = [20260930, 0, -1, 123456789];
const FIXTURE_POINTS: usize = 250;
/// Chunks built per seed (each costs a full 1536-quart biome fill).
const CHUNKS_PER_SEED: usize = 2;

fn load_json(path: &str) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("missing {path}: {e} (generate with the worldgen probe)"));
    serde_json::from_str(&text).unwrap()
}

/// The palette must equal a fresh biome source replayed in vanilla's
/// `fillBiomesFromNoise` order (`LevelChunkSection`: sections
/// bottom-up, then x → y → z), and the fixture's sampled quart must read back
/// the fixture's biome name.
///
/// The comparison uses a *fresh* `BiomeSource` because `Climate.RTree.search`
/// warm-starts from its `lastResult` leaf (`Climate`): a
/// perturbed query history can resolve a boundary point differently. Replaying
/// the exact order the fill used removes that history dependency from the
/// comparison.
#[test]
fn biome_palette_matches_fixture_and_source() {
    let points: Vec<(i32, i32, i32)> = sample_points(FIXTURE_POINTS)
        .into_iter()
        .map(|(x, y, z)| (x as i32, y as i32, z as i32))
        .collect();
    let mut chunks_checked = 0usize;
    let mut quarts_checked = 0usize;
    for seed in SEEDS {
        let fixture = load_json(&format!("tests/fixtures/biome-overworld-{seed}.json"));
        let expected: Vec<&str> = fixture["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["biome"].as_str().unwrap())
            .collect();
        let rs = RandomState::create("minecraft:overworld", seed);
        let sampler = Sampler::from_router(rs.router());
        let source = BiomeSource::from_preset("minecraft:overworld");
        let mut seen = std::collections::HashSet::new();
        for (i, &(qx, qy, qz)) in points.iter().enumerate() {
            let (cx, cz) = (qx >> 2, qz >> 2);
            if !seen.insert((cx, cz)) || seen.len() > CHUNKS_PER_SEED {
                continue;
            }
            let proto = mc_worldgen::fill_from_noise(&rs, cx, cz, &source, -64, 384);
            let min_y = proto.min_y;
            let replay = BiomeSource::from_preset("minecraft:overworld");
            for s in 0..proto.section_count() {
                let quart_min_y = (min_y >> 2) + ((s as i32) << 2);
                for x in 0..4i32 {
                    for y in 0..4i32 {
                        for z in 0..4i32 {
                            let (px, py, pz) = ((cx << 2) + x, quart_min_y + y, (cz << 2) + z);
                            let palette = proto.get_noise_biome(px, py, pz);
                            let direct = replay.get_noise_biome(px, py, pz, &sampler);
                            assert_eq!(
                                palette, direct,
                                "seed={seed} chunk=({cx},{cz}) quart=({px},{py},{pz}) \
                                 palette={} replay={}",
                                biome_name(palette),
                                biome_name(direct)
                            );
                            quarts_checked += 1;
                        }
                    }
                }
            }
            let got = biome_name(proto.get_noise_biome(qx, qy, qz));
            assert_eq!(
                got, expected[i],
                "seed={seed} quart=({qx},{qy},{qz}) rust={got} probe={}",
                expected[i]
            );
            chunks_checked += 1;
        }
    }
    eprintln!("biome palette: {quarts_checked} quarts over {chunks_checked} chunks");
    assert_eq!(chunks_checked, SEEDS.len() * CHUNKS_PER_SEED);
}

/// Every committed `noise_settings.material_rule` resolves and compiles.
#[test]
fn all_surface_rules_compile() {
    let mut compiled = 0usize;
    for id in noise_settings_ids() {
        let mut rs = RandomState::create(id, 20260930);
        let settings = rs.settings_json().clone();
        let source = mc_worldgen::surface_rules::parse_rule_source_with(
            &mc_worldgen::WorldgenData::Vanilla,
            &settings["material_rule"],
        )
        .unwrap_or_else(|why| panic!("{id}: {why}"));
        let min_y = settings["noise"]["min_y"].as_i64().unwrap() as i32;
        let height = settings["noise"]["height"].as_i64().unwrap() as i32;
        // Applying resolves every referenced noise and random factory.
        let _rule = source.apply(min_y, height, 63, &mut rs);
        compiled += 1;
    }
    eprintln!("surface rules compiled: {compiled}");
    assert!(compiled >= 5, "expected the committed noise_settings assets");
}
