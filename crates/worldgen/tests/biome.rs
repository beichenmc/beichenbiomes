//! W4 biome-source parity vs vanilla oracle fixtures.
//!
//! Committed subset (250 quarts × overworld/nether/end × 4 seeds, plus 250
//! zoom blocks × 4 seeds):
//!   cargo test -p mc-worldgen --test biome -- --ignored dump_biome_points
//!   tools/worldgen-probe/gen-biome-fixtures.ps1
//!   cargo test -p mc-worldgen --test biome
//!
//! Full 10,000-quart / 2,000-zoom acceptance (gitignored `tests/fixtures/full/`):
//!   cargo test -p mc-worldgen --test biome dump_biome_points_10k -- --ignored
//!   tools/worldgen-probe/gen-full-biome-fixtures.ps1
//!   cargo test -p mc-worldgen --test biome biome_10k_local -- --ignored

use std::path::Path;

use mc_worldgen::{
    BiomeManager, BiomeSource, MultiNoiseBiomeSource, RandomState, Sampler, biome_name,
    sample_points,
};
use serde_json::{Value, json};

const SEEDS: [i64; 4] = [20260930, 0, -1, 123456789];
const PRESETS: [&str; 3] = ["minecraft:overworld", "minecraft:nether", "minecraft:end"];
const FIXTURE_POINTS: usize = 250;
const FULL_POINTS: usize = 10_000;
const ZOOM_FIXTURE: usize = 250;
const ZOOM_FULL: usize = 2_000;

fn load_json(path: &str) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("missing {path}: {e} (generate with the worldgen probe)"));
    serde_json::from_str(&text).unwrap()
}

fn quarts(count: usize) -> Vec<(i32, i32, i32)> {
    sample_points(count)
        .into_iter()
        .map(|(x, y, z)| (x as i32, y as i32, z as i32))
        .collect()
}

fn settings_id(preset: &str) -> &'static str {
    mc_worldgen::biome_source::noise_settings_for_preset(preset)
}

fn expected_names(fixture: &Value) -> Vec<&str> {
    fixture["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["biome"].as_str().unwrap())
        .collect()
}

fn compare_preset(fixture: &Value, pts: &[(i32, i32, i32)], seed: i64, preset: &str) -> usize {
    let rs = RandomState::create(settings_id(preset), seed);
    let sampler = Sampler::from_router(rs.router());
    let source = BiomeSource::from_preset(preset);
    let expected = expected_names(fixture);
    assert_eq!(expected.len(), pts.len(), "{preset} @{seed} length");
    let mut compared = 0usize;
    for (i, &(qx, qy, qz)) in pts.iter().enumerate() {
        let got = source.get_noise_biome_name(qx, qy, qz, &sampler);
        assert_eq!(
            got, expected[i],
            "{preset} seed={seed} i={i} quart=({qx},{qy},{qz}) rust={got} probe={}",
            expected[i]
        );
        compared += 1;
    }
    compared
}

fn compare_zoom(fixture: &Value, pts: &[(i32, i32, i32)], seed: i64) -> usize {
    let rs = RandomState::create("minecraft:overworld", seed);
    let sampler = Sampler::from_router(rs.router());
    let source = BiomeSource::from_preset("minecraft:overworld");
    let mgr = BiomeManager::for_seed(&source, &sampler, seed);
    if let Some(obf) = fixture["obfuscated_seed"].as_str() {
        let exp: i64 = obf.parse().unwrap();
        assert_eq!(
            mc_worldgen::obfuscate_seed(seed),
            exp,
            "obfuscateSeed({seed})"
        );
    }
    let expected = expected_names(fixture);
    assert_eq!(expected.len(), pts.len(), "zoom @{seed} length");
    let mut compared = 0usize;
    for (i, &(x, y, z)) in pts.iter().enumerate() {
        let got = biome_name(mgr.get_biome(x, y, z));
        assert_eq!(
            got, expected[i],
            "zoom seed={seed} i={i} block=({x},{y},{z}) rust={got} probe={}",
            expected[i]
        );
        compared += 1;
    }
    compared
}

fn fixture_stem(preset: &str) -> &str {
    preset.strip_prefix("minecraft:").unwrap_or(preset)
}

#[test]
fn biome_matches_probe_fixtures() {
    let pts = quarts(FIXTURE_POINTS);
    let mut compared = 0usize;
    for seed in SEEDS {
        for preset in PRESETS {
            let path = format!("tests/fixtures/biome-{}-{seed}.json", fixture_stem(preset));
            let fixture = load_json(&path);
            compared += compare_preset(&fixture, &pts, seed, preset);
        }
    }
    eprintln!("biome fixture comparisons: {compared}");
    assert_eq!(compared, FIXTURE_POINTS * PRESETS.len() * SEEDS.len());
}

#[test]
fn biome_manager_zoom_matches_probe_fixtures() {
    let pts = quarts(ZOOM_FIXTURE);
    let mut compared = 0usize;
    for seed in SEEDS {
        let fixture = load_json(&format!("tests/fixtures/zoom-{seed}.json"));
        compared += compare_zoom(&fixture, &pts, seed);
    }
    eprintln!("zoom fixture comparisons: {compared}");
    assert_eq!(compared, ZOOM_FIXTURE * SEEDS.len());
}

#[test]
fn dimension_json_matches_preset() {
    let overworld = BiomeSource::from_dimension("minecraft:overworld");
    let nether = BiomeSource::from_dimension("minecraft:the_nether");
    let end = BiomeSource::from_dimension("minecraft:the_end");
    let rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    let a = overworld.get_noise_biome(0, 16, 0, &sampler);
    let b = BiomeSource::from_preset("minecraft:overworld").get_noise_biome(0, 16, 0, &sampler);
    assert_eq!(a, b);
    assert_eq!(
        a,
        BiomeSource::from_world_preset("minecraft:overworld").get_noise_biome(0, 16, 0, &sampler)
    );
    let rs_n = RandomState::create("minecraft:nether", 20260930);
    let s_n = Sampler::from_router(rs_n.router());
    assert_eq!(
        nether.get_noise_biome(0, 16, 0, &s_n),
        BiomeSource::from_preset("minecraft:nether").get_noise_biome(0, 16, 0, &s_n)
    );
    let rs_e = RandomState::create("minecraft:end", 20260930);
    let s_e = Sampler::from_router(rs_e.router());
    assert_eq!(
        end.get_noise_biome(0, 16, 0, &s_e),
        BiomeSource::from_preset("minecraft:end").get_noise_biome(0, 16, 0, &s_e)
    );
}

#[test]
fn direct_biomes_list_matches_nether_preset() {
    let biomes = json!([
        {"parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0},"biome":"minecraft:nether_wastes"},
        {"parameters":{"temperature":0.0,"humidity":-0.5,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0},"biome":"minecraft:soul_sand_valley"},
        {"parameters":{"temperature":0.4,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0},"biome":"minecraft:crimson_forest"},
        {"parameters":{"temperature":0.0,"humidity":0.5,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.375},"biome":"minecraft:warped_forest"},
        {"parameters":{"temperature":-0.5,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.175},"biome":"minecraft:basalt_deltas"}
    ]);
    let direct =
        MultiNoiseBiomeSource::create_from_biomes_json(&biomes).expect("test biomes list decodes");
    let preset = MultiNoiseBiomeSource::create_from_preset("minecraft:nether")
        .expect("nether preset decodes");
    let rs = RandomState::create("minecraft:nether", 0);
    let sampler = Sampler::from_router(rs.router());
    for &(qx, qy, qz) in &quarts(64) {
        assert_eq!(
            direct.get_noise_biome(qx, qy, qz, &sampler),
            preset.get_noise_biome(qx, qy, qz, &sampler),
            "direct vs preset at ({qx},{qy},{qz})"
        );
    }
}

#[test]
#[ignore = "10,000 quarts × 3 presets × 4 seeds + 2,000 zoom; needs tests/fixtures/full/"]
fn biome_10k_local() {
    const DIR: &str = "tests/fixtures/full";
    assert!(
        Path::new(DIR).is_dir(),
        "run tools/worldgen-probe/gen-full-biome-fixtures.ps1 first"
    );
    let pts = quarts(FULL_POINTS);
    let mut compared = 0usize;
    for seed in SEEDS {
        for preset in PRESETS {
            let path = format!("{DIR}/biome-{}-{seed}.json", fixture_stem(preset));
            let fixture = load_json(&path);
            compared += compare_preset(&fixture, &pts, seed, preset);
        }
    }
    eprintln!("biome 10k comparisons: {compared}");
    assert_eq!(compared, FULL_POINTS * PRESETS.len() * SEEDS.len());

    let zoom_pts = quarts(ZOOM_FULL);
    let mut zoomed = 0usize;
    for seed in SEEDS {
        let fixture = load_json(&format!("{DIR}/zoom-{seed}.json"));
        zoomed += compare_zoom(&fixture, &zoom_pts, seed);
    }
    eprintln!("zoom 2k comparisons: {zoomed}");
    assert_eq!(zoomed, ZOOM_FULL * SEEDS.len());
}

#[test]
#[ignore = "write tests/fixtures/quarts.json and blocks.json"]
fn dump_biome_points() {
    std::fs::create_dir_all("tests/fixtures").unwrap();
    let arr: Vec<Value> = quarts(FIXTURE_POINTS)
        .iter()
        .map(|&(x, y, z)| json!([x, y, z]))
        .collect();
    std::fs::write(
        "tests/fixtures/quarts.json",
        serde_json::to_string(&arr).unwrap(),
    )
    .unwrap();
    std::fs::write(
        "tests/fixtures/blocks.json",
        serde_json::to_string(&arr).unwrap(),
    )
    .unwrap();
}

#[test]
#[ignore = "write tests/fixtures/full/quarts-10k.json and blocks-2k.json"]
fn dump_biome_points_10k() {
    std::fs::create_dir_all("tests/fixtures/full").unwrap();
    let arr: Vec<Value> = quarts(FULL_POINTS)
        .iter()
        .map(|&(x, y, z)| json!([x, y, z]))
        .collect();
    std::fs::write(
        "tests/fixtures/full/quarts-10k.json",
        serde_json::to_string(&arr).unwrap(),
    )
    .unwrap();
    let zoom: Vec<Value> = quarts(ZOOM_FULL)
        .iter()
        .map(|&(x, y, z)| json!([x, y, z]))
        .collect();
    std::fs::write(
        "tests/fixtures/full/blocks-2k.json",
        serde_json::to_string(&zoom).unwrap(),
    )
    .unwrap();
}
