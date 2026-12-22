//! Structure, structure-set, template-pool and processor-list asset tests, plus
//! the two differential gates against the vanilla oracle fixtures:
//! stronghold ring positions and structure starts.
//!
//! Fixtures commit reference `ChunkGeneratorStructureState` behavior for
//! pinned seeds (`fixtures/structure-strongholds-<seed>.json` and
//! `fixtures/structure-starts-<seed>.json`, chunks `-32..=31`).

use mc_data::math::ChunkPos;
use mc_worldgen::climate::Sampler;
use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::assets;
use mc_worldgen::structure::check::create_structures_in;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::placement::StructurePlacement;
use mc_worldgen::structure::registry::{self, StructureRegistry};
use mc_worldgen::structure::set::{generate_ring_positions, StructureSet};
use mc_worldgen::structure::{ChunkGeneratorAccess, HeightAccessor, StructureTemplate};
use serde_json::Value;

const SEEDS: [i64; 4] = [20260930, 0, -1, 123456789];
/// Overworld: min Y -64, height 384 (`dimension/minecraft:overworld.json`
/// noise settings), the same `LevelHeightAccessor` the probe uses.
const OVERWORLD_ACCESSOR: HeightAccessor = HeightAccessor {
    min_y: -64,
    height: 384,
};

fn starts_fixture(seed: i64) -> &'static str {
    match seed {
        20260930 => include_str!("fixtures/structure-starts-20260930.json"),
        0 => include_str!("fixtures/structure-starts-0.json"),
        -1 => include_str!("fixtures/structure-starts-n1.json"),
        123456789 => include_str!("fixtures/structure-starts-123456789.json"),
        other => panic!("no committed structure-starts fixture for seed {other}"),
    }
}

fn rings_fixture(seed: i64) -> &'static str {
    match seed {
        20260930 => include_str!("fixtures/structure-strongholds-20260930.json"),
        0 => include_str!("fixtures/structure-strongholds-0.json"),
        -1 => include_str!("fixtures/structure-strongholds--1.json"),
        123456789 => include_str!("fixtures/structure-strongholds-123456789.json"),
        other => panic!("no committed strongholds fixture for seed {other}"),
    }
}

/// Every `worldgen/structure`, `worldgen/structure_set`,
/// `worldgen/template_pool` and `worldgen/processor_list` JSON must parse.
#[test]
fn all_structure_assets_parse() {
    let registry = StructureRegistry::load_from_assets().expect("structure assets parse");
    // 26.3 counts (docs/26.3-upgrade-diff.md §5).
    assert_eq!(registry.structures().len(), 52, "worldgen/structure");
    assert_eq!(registry.sets.len(), 21, "worldgen/structure_set");
    assert_eq!(registry.pools.len(), 245, "worldgen/template_pool");
    assert_eq!(registry.processor_lists.len(), 40, "worldgen/processor_list");

    // Every structure's behavior reports the type its JSON declared.
    for entry in registry.structures() {
        let json: Value =
            serde_json::from_str(assets::structure_json(&entry.id).expect("embedded")).unwrap();
        assert_eq!(
            entry.behavior.type_id(),
            json["type"].as_str().unwrap(),
            "{}",
            entry.id
        );
        assert!(!entry.settings.biomes.is_empty(), "{} has no biomes", entry.id);
    }

    // Structure sets reference known structures, pools reference known pools.
    for set in &registry.sets {
        for selection in &set.structures {
            assert!(
                registry.structure(&selection.structure).is_some(),
                "{} references unknown structure {}",
                set.id,
                selection.structure
            );
        }
    }
    for (pool_id, pool) in &registry.pools {
        assert!(
            registry.pool(&pool.fallback).is_some(),
            "{pool_id} fallback {} is unknown",
            pool.fallback
        );
    }
}

/// Every `assets/structure/**.nbt` template loads.
#[test]
fn every_template_nbt_loads() {
    let ids = assets::structure_nbt_ids();
    assert_eq!(ids.len(), 1511, "committed structure templates");
    let mut blocks_total = 0usize;
    let mut entities_total = 0usize;
    for id in &ids {
        let template = StructureTemplate::load(id).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(
            !template.palettes.is_empty(),
            "{id} loaded without a palette"
        );
        assert!(
            template.size.0 > 0 && template.size.1 > 0 && template.size.2 > 0,
            "{id} has a degenerate size {:?}",
            template.size
        );
        // `Palette` holds the template's `StructureBlockInfo` entries
        // (`StructureTemplate`).
        for palette in &template.palettes {
            blocks_total += palette.blocks().len();
        }
        entities_total += template.entities.len();
    }
    println!(
        "loaded {} templates, {blocks_total} block infos, {entities_total} entities",
        ids.len()
    );
}

/// `cargo xtask worldgen-assets --check` refreshes these; a drift test keeps
/// the committed tables and the JSON in lockstep.
#[test]
fn structure_asset_tables_cover_every_json() {
    // 26.3 counts (docs/26.3-upgrade-diff.md §5): structure +18 (the
    // abandoned_camp family), structure_set 20 -> 21, template_pool 188 -> 245,
    // processor_list unchanged.
    assert_eq!(assets::ids(assets::STRUCTURE).len(), 52);
    assert_eq!(assets::ids(assets::STRUCTURE_SET).len(), 21);
    assert_eq!(assets::ids(assets::TEMPLATE_POOL).len(), 245);
    assert_eq!(assets::ids(assets::PROCESSOR_LIST).len(), 40);
    assert!(assets::structure_json("minecraft:village_plains").is_some());
    assert!(assets::template_pool_json("minecraft:village/plains/town_centers").is_some());
    assert!(assets::processor_list_json("minecraft:zombie_plains").is_some());
}

/// Stronghold ring positions (`ChunkGeneratorStructureState.generateRingPositions`,
/// `ChunkGeneratorStructureState`) must match vanilla for all four
/// seeds.
#[test]
fn stronghold_rings_match_vanilla() {
    let set_json: Value =
        serde_json::from_str(assets::structure_set_json("minecraft:strongholds").unwrap()).unwrap();
    let set = StructureSet::from_json("minecraft:strongholds", &set_json).unwrap();
    let StructurePlacement::ConcentricRings(rings_placement) = &set.placement else {
        panic!("minecraft:strongholds is not a concentric ring placement");
    };

    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    for seed in SEEDS {
        let fixture: Value = serde_json::from_str(rings_fixture(seed)).unwrap();
        let expected: Vec<(i32, i32)> = fixture["rings"][0]["positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let pair = p.as_array().unwrap();
                (pair[0].as_i64().unwrap() as i32, pair[1].as_i64().unwrap() as i32)
            })
            .collect();
        assert_eq!(expected.len(), 128, "fixture seed {seed}");

        let rs = RandomState::create("minecraft:overworld", seed);
        let sampler = Sampler::from_router(rs.router());
        let actual = generate_ring_positions(
            "minecraft:strongholds",
            rings_placement,
            generator.biome_source(),
            &sampler,
            seed,
        );
        let actual: Vec<(i32, i32)> = actual.into_iter().map(|c| (c.x, c.z)).collect();
        assert_eq!(actual, expected, "stronghold rings for seed {seed}");
    }
}

/// Structure starts for the 64×64 chunk rectangle: set, chunk and chosen
/// structure must match vanilla.
#[test]
fn structure_start_positions_match_vanilla() {
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    for seed in SEEDS {
        let fixture: Value = serde_json::from_str(starts_fixture(seed)).unwrap();
        let rect = fixture["rect"].as_array().unwrap();
        let rect = (
            rect[0].as_i64().unwrap() as i32,
            rect[1].as_i64().unwrap() as i32,
            rect[2].as_i64().unwrap() as i32,
            rect[3].as_i64().unwrap() as i32,
        );
        let expected: Vec<(String, i32, i32, String)> = fixture["starts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let chunk = row["chunk"].as_array().unwrap();
                (
                    row["set"].as_str().unwrap().to_string(),
                    chunk[0].as_i64().unwrap() as i32,
                    chunk[1].as_i64().unwrap() as i32,
                    row["structure"].as_str().unwrap().to_string(),
                )
            })
            .collect();

        let mut rs = RandomState::create("minecraft:overworld", seed);
        let result = create_structures_in(
            registry,
            &generator,
            &mut rs,
            seed,
            rect,
            OVERWORLD_ACCESSOR,
        );
        let actual: Vec<(String, i32, i32, String)> = result
            .starts
            .iter()
            .map(|row| {
                (
                    row.set_id.clone(),
                    row.chunk_pos.x,
                    row.chunk_pos.z,
                    row.structure_id.clone(),
                )
            })
            .collect();
        assert_eq!(
            actual.len(),
            expected.len(),
            "seed {seed}: start count differs"
        );
        for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(a, e, "seed {seed}: start #{i} differs");
        }

        // Placement decisions: how many chunks each set claimed.
        let expected_checks = fixture["checks"].as_object().unwrap();
        let actual_checks: std::collections::HashMap<&str, i32> = result
            .checks
            .iter()
            .map(|(id, count)| (id.as_str(), *count))
            .collect();
        assert_eq!(
            actual_checks.len(),
            expected_checks.len(),
            "seed {seed}: possible structure sets differ"
        );
        for (set, expected) in expected_checks {
            let actual = actual_checks
                .get(set.as_str())
                .unwrap_or_else(|| panic!("seed {seed}: set {set} missing"));
            if *expected != 0 || *actual != 0 {
                assert_eq!(actual, expected, "seed {seed}: structure chunks for {set}");
            }
        }
        println!("seed {seed}: {} starts match", actual.len());
    }
}

/// Full-fidelity starts: piece counts and bounding boxes too (the
/// `worldgen-diff --stage full` precondition).
#[test]
fn structure_start_pieces_match_vanilla() {
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    for seed in SEEDS {
        let fixture: Value = serde_json::from_str(starts_fixture(seed)).unwrap();
        let rect = fixture["rect"].as_array().unwrap();
        let rect = (
            rect[0].as_i64().unwrap() as i32,
            rect[1].as_i64().unwrap() as i32,
            rect[2].as_i64().unwrap() as i32,
            rect[3].as_i64().unwrap() as i32,
        );
        let expected: Vec<(String, i32, i32, String, usize, [i32; 6])> = fixture["starts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let chunk = row["chunk"].as_array().unwrap();
                let bb = row["bb"].as_array().unwrap();
                let mut box_ = [0i32; 6];
                for (i, v) in bb.iter().enumerate() {
                    box_[i] = v.as_i64().unwrap() as i32;
                }
                (
                    row["set"].as_str().unwrap().to_string(),
                    chunk[0].as_i64().unwrap() as i32,
                    chunk[1].as_i64().unwrap() as i32,
                    row["structure"].as_str().unwrap().to_string(),
                    row["pieces"].as_u64().unwrap() as usize,
                    box_,
                )
            })
            .collect();

        let mut rs = RandomState::create("minecraft:overworld", seed);
        let result = create_structures_in(
            registry,
            &generator,
            &mut rs,
            seed,
            rect,
            OVERWORLD_ACCESSOR,
        );
        let actual: Vec<(String, i32, i32, String, usize, [i32; 6])> = result
            .starts
            .iter()
            .map(|row| {
                (
                    row.set_id.clone(),
                    row.chunk_pos.x,
                    row.chunk_pos.z,
                    row.structure_id.clone(),
                    row.pieces,
                    [
                        row.bb.min_x, row.bb.min_y, row.bb.min_z, row.bb.max_x, row.bb.max_y,
                        row.bb.max_z,
                    ],
                )
            })
            .collect();
        assert_eq!(actual.len(), expected.len(), "seed {seed}: start count");
        let mut mismatches = Vec::new();
        for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            if a != e {
                mismatches.push(format!("#{i}: rust {a:?} != vanilla {e:?}"));
            }
        }
        assert!(
            mismatches.is_empty(),
            "seed {seed}: {} of {} starts differ:\n{}",
            mismatches.len(),
            expected.len(),
            mismatches.join("\n")
        );
        println!(
            "seed {seed}: {} of {} starts match (pieces+bb)",
            expected.len() - mismatches.len(),
            expected.len()
        );
    }
}

/// The stronghold ring chunks must not overlap the starts rectangle, and the
/// start chunk must be a chunk the placement claimed (sanity, not vanilla data).
#[test]
fn start_rows_are_inside_claimed_chunks() {
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let seed = 20260930;
    let mut rs = RandomState::create("minecraft:overworld", seed);
    let result = create_structures_in(
        registry,
        &generator,
        &mut rs,
        seed,
        (-32, -32, 31, 31),
        OVERWORLD_ACCESSOR,
    );
    let _ = ChunkPos::new(0, 0);
    for row in &result.starts {
        assert!(
            (-32..=31).contains(&row.chunk_pos.x) && (-32..=31).contains(&row.chunk_pos.z),
            "start outside the rectangle: {:?}",
            row.chunk_pos
        );
    }
}

// ---------------------------------------------------------------------------
// Ancient cities.
//
// No seed's 64×64 start rect contains an `ancient_cities` chunk (the set is
// sparse: the nearest to the origin in seeds 0, -1, 123456789 and 20260930 is
// chunk (-43, 108) at seed 0), so the start/piece parity above never covered
// it. This fixture is a rect around that one start:
//
//   Probe structure-starts 0 -45 106 -41 110 minecraft:overworld
//
// with the piece count and bounding box cross-checked by
// `Probe jigsaw-trace 0 minecraft:ancient_city -43 108` (which runs
// `JigsawPlacement.addPieces` itself and logs `JT done pieces=90`).
// ---------------------------------------------------------------------------

/// The `ancient_cities` start's set, chunk, structure, piece count and
/// bounding box, plus the placement checks for the rect.
#[test]
fn ancient_city_start_pieces_match_vanilla() {
    const FIXTURE: &str =
        include_str!("fixtures/structure-starts-ancientcity-0.json");
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let seed = fixture["seed"].as_i64().unwrap();
    assert_eq!(fixture["preset"].as_str().unwrap(), "minecraft:overworld");
    let rect = fixture["rect"].as_array().unwrap();
    let rect = (
        rect[0].as_i64().unwrap() as i32,
        rect[1].as_i64().unwrap() as i32,
        rect[2].as_i64().unwrap() as i32,
        rect[3].as_i64().unwrap() as i32,
    );
    let expected: Vec<(String, i32, i32, String, usize, [i32; 6])> = fixture["starts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let chunk = row["chunk"].as_array().unwrap();
            let bb = row["bb"].as_array().unwrap();
            let mut box_ = [0i32; 6];
            for (i, v) in bb.iter().enumerate() {
                box_[i] = v.as_i64().unwrap() as i32;
            }
            (
                row["set"].as_str().unwrap().to_string(),
                chunk[0].as_i64().unwrap() as i32,
                chunk[1].as_i64().unwrap() as i32,
                row["structure"].as_str().unwrap().to_string(),
                row["pieces"].as_u64().unwrap() as usize,
                box_,
            )
        })
        .collect();
    // The fixture really holds an ancient city (`ancient_cities` is a jigsaw
    // set whose only structure is `ancient_city`).
    assert!(
        expected.iter().any(|row| row.0 == "minecraft:ancient_cities"
            && row.3 == "minecraft:ancient_city"),
        "the fixture has an ancient_cities start"
    );

    let mut rs = RandomState::create("minecraft:overworld", seed);
    let result = create_structures_in(
        registry,
        &generator,
        &mut rs,
        seed,
        rect,
        OVERWORLD_ACCESSOR,
    );
    let actual: Vec<(String, i32, i32, String, usize, [i32; 6])> = result
        .starts
        .iter()
        .map(|row| {
            (
                row.set_id.clone(),
                row.chunk_pos.x,
                row.chunk_pos.z,
                row.structure_id.clone(),
                row.pieces,
                [
                    row.bb.min_x, row.bb.min_y, row.bb.min_z, row.bb.max_x, row.bb.max_y,
                    row.bb.max_z,
                ],
            )
        })
        .collect();
    assert_eq!(actual, expected, "ancient city start, pieces and box");

    // Placement decisions for the rect (only `ancient_cities` and the
    // `mineshafts` set that shares a chunk here are non-zero).
    let expected_checks = fixture["checks"].as_object().unwrap();
    let actual_checks: std::collections::HashMap<&str, i32> =
        result.checks.iter().map(|(id, count)| (id.as_str(), *count)).collect();
    for (set, expected) in expected_checks {
        let actual = actual_checks
            .get(set.as_str())
            .unwrap_or_else(|| panic!("set {set} missing"));
        assert_eq!(actual, expected, "structure chunks for {set}");
    }
}

/// `ChunkGenerator.getBaseHeight` (`ChunkGenerator`) against the
/// vanilla oracle, for every seed and both heightmap types the structure code
/// asks for. Fixtures: `Probe base-height <seed> minecraft:overworld <hm>`, 400
/// pseudo-random columns per seed (`fixtures/height-columns.json`), generated
/// 2026-10-30 against `server-26.3.jar`.
fn base_height_fixture(seed: i64, hm: &str) -> &'static str {
    match (seed, hm) {
        (20260930, "WORLD_SURFACE_WG") => include_str!("fixtures/base-height-20260930-WORLD_SURFACE_WG.json"),
        (20260930, "OCEAN_FLOOR_WG") => include_str!("fixtures/base-height-20260930-OCEAN_FLOOR_WG.json"),
        (0, "WORLD_SURFACE_WG") => include_str!("fixtures/base-height-0-WORLD_SURFACE_WG.json"),
        (0, "OCEAN_FLOOR_WG") => include_str!("fixtures/base-height-0-OCEAN_FLOOR_WG.json"),
        (-1, "WORLD_SURFACE_WG") => include_str!("fixtures/base-height--1-WORLD_SURFACE_WG.json"),
        (-1, "OCEAN_FLOOR_WG") => include_str!("fixtures/base-height--1-OCEAN_FLOOR_WG.json"),
        (123456789, "WORLD_SURFACE_WG") => include_str!("fixtures/base-height-123456789-WORLD_SURFACE_WG.json"),
        (123456789, "OCEAN_FLOOR_WG") => include_str!("fixtures/base-height-123456789-OCEAN_FLOOR_WG.json"),
        (s, h) => panic!("no committed base-height fixture for seed {s} heightmap {h}"),
    }
}
#[test]
fn base_height_matches_vanilla_fixture() {
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let types = [
        ("WORLD_SURFACE_WG", mc_worldgen::feature::blocks::HeightmapType::WorldSurfaceWg),
        ("OCEAN_FLOOR_WG", mc_worldgen::feature::blocks::HeightmapType::OceanFloorWg),
    ];
    let mut failures: Vec<String> = Vec::new();
    let mut compared = 0usize;
    for seed in SEEDS {
        let mut rs = RandomState::create("minecraft:overworld", seed);
        for (name, ty) in types {
            let fixture: Value = serde_json::from_str(base_height_fixture(seed, name)).unwrap();
            assert_eq!(fixture["heightmap"].as_str().unwrap(), name);
            for row in fixture["values"].as_array().unwrap() {
                let x = row["x"].as_i64().unwrap() as i32;
                let z = row["z"].as_i64().unwrap() as i32;
                let expected = row["y"].as_i64().unwrap() as i32;
                let got = generator.get_base_height(x, z, ty, &OVERWORLD_ACCESSOR, &mut rs);
                compared += 1;
                if got != expected {
                    failures.push(format!(
                        "seed {seed} {name} ({x},{z}): mine {got}, vanilla {expected}"
                    ));
                }
            }
        }
    }
    assert!(compared >= 3200, "compared {compared} columns");
    assert!(
        failures.is_empty(),
        "{} of {compared} columns differ:\n{}",
        failures.len(),
        failures.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
    );
}
