//! Structure `spawn_overrides` reach the natural spawner
//! (`ChunkGenerator.getMobsAt`, `ChunkGenerator`) — the lists
//! `NaturalSpawner.mobsAt` (`NaturalSpawner`) picks from:
//!
//! - the parsed override tables match the vanilla JSON/codec shape
//!   (`Weighted.codec(MapCodec)` keeps `{type, minCount, maxCount, weight}`
//!   FLAT on the entry, `Weighted`);
//! - inside a real generated structure (pillager outpost / ocean monument /
//!   swamp hut in the overworld, fortress in the nether) the override list is
//!   the answer, with its own weights and bounding-box kind;
//! - outside every structure the biome list is the answer;
//! - `NetherFortressStructure.FORTRESS_ENEMIES`
//!   (`NetherFortressStructure`) replaces both inside the fortress.
//!
//! Chunks come from the real generator (`GenDriver`, the live engine), so the
//! starts, pieces and reference maps are the ones the server reads. The
//! structure starts below are the seeds' own (found with
//! `StructureCheck.checkStart` + `canCreateStructure`, `StructureCheck`).

use std::sync::Arc;

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::LegacyRandomSource;
use mc_worldgen::chunkgen::mobs_at;
use mc_worldgen::chunkgen::{GenCache, GenDriver};
use mc_worldgen::mob_spawns::{mob_spawns_for_biome, MobCategory, SpawnerData};
use mc_worldgen::structure::registry;
use mc_worldgen::structure::BoundingType;

/// The vanilla-profile seed the testkit and the fixtures use.
const SEED: i64 = 20260930;

fn names(list: &[SpawnerData]) -> Vec<&'static str> {
    list.iter().map(SpawnerData::type_name).collect()
}

fn id(name: &str) -> u16 {
    mc_data::entity::EntityType::from_name(name)
        .unwrap_or_else(|| panic!("unknown entity type {name}"))
        .0
}

fn entry(type_name: &str, min_count: i32, max_count: i32, weight: i32) -> SpawnerData {
    SpawnerData {
        type_id: id(type_name),
        min_count,
        max_count,
        weight,
    }
}

/// The overworld's `LevelHeightAccessor` (`dimension/minecraft/overworld`).
fn overworld(seed: i64) -> (Arc<GenCache>, GenDriver) {
    let cache = Arc::new(GenCache::new(seed, false));
    let driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    (cache, driver)
}

/// The nether's `LevelHeightAccessor` (`dimension/minecraft/the_nether`).
fn nether(seed: i64) -> (Arc<GenCache>, GenDriver) {
    let cache = Arc::new(GenCache::new(seed, false));
    let driver = GenDriver::new(cache.clone(), "nether", None, 0, 256);
    (cache, driver)
}

/// The first block inside a piece of structure `id` in `chunk`, after the chunk
/// is generated (the shape the testkit's `block_in_a_fortress_piece` uses).
fn piece_pos(driver: &mut GenDriver, chunk: ChunkPos, id: &str, y: (i32, i32)) -> BlockPos {
    driver
        .generate(chunk)
        .unwrap_or_else(|e| panic!("generate {chunk:?}: {e}"));
    let want = |name: &str| name == id;
    for x in (chunk.x << 4)..(chunk.x << 4) + 16 {
        for z in (chunk.z << 4)..(chunk.z << 4) + 16 {
            for y in y.0..=y.1 {
                let pos = BlockPos::new(x, y, z);
                if driver.structure_piece_at(pos, &want) {
                    return pos;
                }
            }
        }
    }
    panic!("no {id} piece in {chunk:?}");
}

/// The first block in `chunk` whose `getMobsAt` answer for `category` is not
/// the biome's list — i.e. a position inside a `bounding_box: full` structure,
/// which has no pieces to probe.
fn covered_pos(
    cache: &GenCache,
    driver: &mut GenDriver,
    chunk: ChunkPos,
    category: MobCategory,
    biome: u16,
    y: (i32, i32),
) -> BlockPos {
    driver
        .generate(chunk)
        .unwrap_or_else(|e| panic!("generate {chunk:?}: {e}"));
    let biome_list = mob_spawns_for_biome(biome).mobs(category);
    for x in (chunk.x << 4)..(chunk.x << 4) + 16 {
        for z in (chunk.z << 4)..(chunk.z << 4) + 16 {
            for y in y.0..=y.1 {
                let pos = BlockPos::new(x, y, z);
                if mobs_at::get_mobs_at(cache, None, biome, category, pos) != biome_list {
                    return pos;
                }
            }
        }
    }
    panic!("no override-covered position in {chunk:?}");
}

fn value(json: &str, path: &[&str]) -> serde_json::Value {
    let mut node: serde_json::Value = serde_json::from_str(json).expect("json");
    for key in path {
        node = node[key].clone();
    }
    node
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// The fortress's `spawn_overrides.monster`
/// (`worldgen/structure/fortress.json`) parses as the codec reads it:
/// `WeightedList.codec(SpawnerData.CODEC)` keeps the spawner fields FLAT next
/// to `weight` (`Weighted`), which is what the port used to miss by
/// reading `entry["data"]` (absent in every document, so every entry came back
/// null).
#[test]
fn fortress_spawn_override_parses_the_vanilla_list() {
    let registry = registry::global();
    let fortress = registry.structure("minecraft:fortress").expect("fortress");
    let over = fortress
        .settings
        .spawn_override(MobCategory::Monster)
        .expect("fortress overrides monster");
    assert_eq!(over.bounding_box, BoundingType::Piece, "fortress box type");
    assert_eq!(
        over.spawns.as_ref(),
        [
            entry("minecraft:blaze", 2, 3, 10),
            entry("minecraft:zombified_piglin", 4, 4, 5),
            entry("minecraft:wither_skeleton", 5, 5, 8),
            entry("minecraft:skeleton", 5, 5, 2),
            entry("minecraft:magma_cube", 4, 4, 3),
        ]
        .as_slice()
    );
    // `spawn_overrides` on the fortress carries `monster` only.
    for category in MobCategory::ALL {
        if category == MobCategory::Monster {
            continue;
        }
        assert!(
            fortress.settings.spawn_override(category).is_none(),
            "fortress must not override {category:?}"
        );
    }
    // `StructureSpawnOverride.spawns` is a `WeightedList`: its total weight is
    // what `getRandom` draws over.
    assert_eq!(
        mc_worldgen::mob_spawns::total_weight(&over.spawns),
        28,
        "10 blaze + 5 zombified piglin + 8 wither skeleton + 2 skeleton + 3 magma cube"
    );
}

/// Every structure's `spawn_overrides` in the registry matches its JSON: the
/// bounding-box kind, the weights, the counts and the entry order. Includes the
/// all-empty overrides (`ancient_city`, `trial_chambers`) — a `WeightedList`
/// with `totalWeight == 0` is the `selector == null` case, so `getRandom` must
/// draw nothing for it.
#[test]
fn every_spawn_override_matches_its_json() {
    let registry = registry::global();
    let mut categories = 0usize;
    for structure in registry.structures() {
        let json = mc_worldgen::structure::assets::structure_json(&structure.id).expect("embedded");
        let declared = value(json, &["spawn_overrides"]);
        let declared = declared.as_object().cloned().unwrap_or_default();
        assert_eq!(
            structure.settings.spawn_overrides.len(),
            declared.len(),
            "{} override categories",
            structure.id
        );
        for (category_name, body) in &declared {
            let category = MobCategory::from_name(category_name)
                .unwrap_or_else(|| panic!("{} bad category {category_name}", structure.id));
            let over = structure
                .settings
                .spawn_override(category)
                .unwrap_or_else(|| panic!("{} missing {category_name}", structure.id));
            let expected_box = match body["bounding_box"].as_str().expect("bounding_box") {
                "piece" => BoundingType::Piece,
                "full" => BoundingType::Structure,
                other => panic!("{} bad box {other}", structure.id),
            };
            assert_eq!(
                over.bounding_box, expected_box,
                "{} {category_name}",
                structure.id
            );
            let spawns = body["spawns"].as_array().expect("spawns");
            assert_eq!(
                over.spawns.len(),
                spawns.len(),
                "{} {category_name}",
                structure.id
            );
            for (parsed, raw) in over.spawns.iter().zip(spawns) {
                assert_eq!(
                    parsed.type_name(),
                    raw["type"].as_str().unwrap(),
                    "{} {category_name} entry order/type",
                    structure.id
                );
                let count = &raw["count"];
                let (min, max) = match count.as_i64() {
                    Some(n) => (n, n),
                    None => (count["min_inclusive"].as_i64().unwrap(), count["max_inclusive"].as_i64().unwrap()),
                };
                assert_eq!(parsed.min_count, min as i32, "{} {category_name} count min", structure.id);
                assert_eq!(parsed.max_count, max as i32, "{} {category_name} count max", structure.id);
                assert_eq!(
                    parsed.weight,
                    raw["weight"].as_i64().unwrap() as i32,
                    "{} {category_name} weight",
                    structure.id
                );
            }
            categories += 1;
        }
    }
    // Vanilla 26.2: fortress 1, monument 3, pillager_outpost 1, swamp_hut 2,
    // ancient_city 8, trial_chambers 8.
    assert_eq!(categories, 23, "override categories across all structures");
}

/// `NetherFortressStructure.FORTRESS_ENEMIES` (`NetherFortressStructure`).
#[test]
fn fortress_enemies_match_vanilla() {
    let list = mc_worldgen::structure::structures::nether_fortress::fortress_enemies();
    assert_eq!(
        list,
        [
            entry("minecraft:blaze", 2, 3, 10),
            entry("minecraft:zombified_piglin", 4, 4, 5),
            entry("minecraft:wither_skeleton", 5, 5, 8),
            entry("minecraft:skeleton", 5, 5, 2),
            entry("minecraft:magma_cube", 4, 4, 3),
        ]
        .as_slice(),
        "FORTRESS_ENEMIES order and weights feed WeightedList.getRandom"
    );
    assert_eq!(
        mc_worldgen::mob_spawns::total_weight(list),
        28,
        "`WeightedRandom.getTotalWeight` of the fortress list"
    );
}

// ---------------------------------------------------------------------------
// Generated structures
// ---------------------------------------------------------------------------

/// `minecraft:fortress` in the nether (seed 20260930, chunk 38,-13): the
/// structure flag makes `mobsAt` answer `FORTRESS_ENEMIES` for `monster`, and
/// `ChunkGenerator.getMobsAt` answers the same entries through the JSON
/// override (`bounding_box: piece`). Blaze and wither skeleton are both
/// reachable picks; a nether-wastes biome monster (ghast) never is.
#[test]
fn fortress_position_spawns_from_the_fortress_list() {
    let (cache, mut driver) = nether(SEED);
    let chunk = ChunkPos::new(38, -13);
    assert!(
        driver
            .started_structures(chunk)
            .iter()
            .any(|s| s == "minecraft:fortress"),
        "seed {SEED} starts a fortress in {chunk:?}"
    );
    let pos = piece_pos(&mut driver, chunk, "minecraft:fortress", (32, 120));

    // `NaturalSpawner.isInNetherFortressBounds`'s structure half:
    // `StructureManager.getStructureAt(pos, FORTRESS).isValid()`.
    assert!(
        mobs_at::structure_at(&cache, pos, "minecraft:fortress"),
        "the generated start covers {pos:?}"
    );

    let nether_wastes = mc_data::synced::biome_id("minecraft:nether_wastes").expect("biome");
    let fortress_list = mc_worldgen::structure::structures::nether_fortress::fortress_enemies();
    assert_eq!(
        mobs_at::mobs_at(
            &cache,
            None,
            nether_wastes,
            MobCategory::Monster,
            pos,
            true
        ),
        fortress_list,
        "monster inside the fortress"
    );
    // `getMobsAt` for the same position: the structure override, which vanilla
    // keeps identical to FORTRESS_ENEMIES.
    let over = mobs_at::get_mobs_at(&cache, None, nether_wastes, MobCategory::Monster, pos);
    assert_eq!(names(over), names(fortress_list), "override == FORTRESS_ENEMIES");

    // 1000 draws stay inside the list and hit both headline entries: the blaze
    // occupies [0,10) of the 28 total weight and the wither skeleton [15,23)
    // (`WeightedList.getRandom`'s cumulative scan).
    let mut random = LegacyRandomSource::new(SEED);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..1000 {
        let pick = mobs_at::random_mob_at(
            &cache,
            None,
            nether_wastes,
            MobCategory::Monster,
            pos,
            true,
            &mut random,
        )
        .expect("the fortress list is non-empty");
        assert!(fortress_list.contains(&pick), "{pick:?} came from the fortress list");
        seen.insert(pick.type_name());
    }
    assert!(seen.contains("minecraft:blaze"), "blazes spawn, saw {seen:?}");
    assert!(
        seen.contains("minecraft:wither_skeleton"),
        "wither skeletons spawn, saw {seen:?}"
    );
    assert!(
        !seen.contains("minecraft:ghast"),
        "a nether-wastes monster must not be picked inside the fortress"
    );
}

/// Outside every structure the biome list is the answer — the
/// `Biome.getMobSettings().getMobs(category)` fallback of `getMobsAt`
/// (`ChunkGenerator`), and `mobsAt` without the fortress flag.
#[test]
fn outside_every_structure_the_biome_list_is_used() {
    let (cache, mut driver) = nether(SEED);
    // The origin chunk starts nothing, and no generated structure reaches it.
    let chunk = ChunkPos::new(0, 0);
    assert!(
        driver.started_structures(chunk).is_empty(),
        "seed {SEED} starts nothing at {chunk:?}"
    );
    driver.generate(chunk).expect("generate");
    let nether_wastes = mc_data::synced::biome_id("minecraft:nether_wastes").expect("biome");
    let biome_list = mob_spawns_for_biome(nether_wastes).mobs(MobCategory::Monster);
    assert!(!biome_list.is_empty(), "nether wastes spawn monsters");

    let mut checked = 0usize;
    for dx in (0..16).step_by(4) {
        for dz in (0..16).step_by(4) {
            let pos = BlockPos::new((chunk.x << 4) + dx, 64, (chunk.z << 4) + dz);
            assert!(
                !mobs_at::structure_at(&cache, pos, "minecraft:fortress"),
                "{pos:?} is not in a fortress"
            );
            assert_eq!(
                mobs_at::get_mobs_at(&cache, None, nether_wastes, MobCategory::Monster, pos),
                biome_list,
                "{pos:?} has no structure: the biome list"
            );
            assert_eq!(
                mobs_at::mobs_at(
                    &cache,
                    None,
                    nether_wastes,
                    MobCategory::Monster,
                    pos,
                    false
                ),
                biome_list
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 16, "four by four sampled columns");

    // The fortress flag bypasses the structure lookup entirely
    // (`NaturalSpawner.mobsAt`'s first branch), so the same position answers
    // FORTRESS_ENEMIES with it — the vanilla conjunction is only the
    // `NETHER_BRICKS` floor, which the server checks before it asks.
    let pos = BlockPos::new(0, 64, 0);
    assert_eq!(
        mobs_at::mobs_at(
            &cache,
            None,
            nether_wastes,
            MobCategory::Monster,
            pos,
            true
        ),
        mc_worldgen::structure::structures::nether_fortress::fortress_enemies()
    );
    assert!(mobs_at::random_mob_at(
        &cache,
        None,
        nether_wastes,
        MobCategory::Monster,
        pos,
        false,
        &mut LegacyRandomSource::new(SEED)
    )
    .is_some());
}

/// `minecraft:pillager_outpost` (`bounding_box: full`, seed 20260930 chunk
/// 38,-114): the pillager list covers the start's whole bounding box, which is
/// what makes an outpost spawn pillagers instead of the biome's monsters.
#[test]
fn outpost_position_spawns_pillagers() {
    let (cache, mut driver) = overworld(SEED);
    let chunk = ChunkPos::new(38, -114);
    assert!(
        driver
            .started_structures(chunk)
            .iter()
            .any(|s| s == "minecraft:pillager_outpost"),
        "seed {SEED} starts an outpost in {chunk:?}"
    );
    let plains = mc_data::synced::biome_id("minecraft:plains").expect("biome");
    // A position inside one of the outpost's own pieces: the jigsaw places them
    // at the surface, and `bounding_box: full` covers the whole start box.
    let pos = piece_pos(&mut driver, chunk, "minecraft:pillager_outpost", (-64, 320));
    assert!(
        mobs_at::structure_at(&cache, pos, "minecraft:pillager_outpost"),
        "the outpost's start box covers {pos:?}"
    );
    let list = mobs_at::get_mobs_at(&cache, None, plains, MobCategory::Monster, pos);
    assert_eq!(
        names(list),
        vec!["minecraft:pillager"],
        "the outpost overrides the monster list with one pillager"
    );
    assert_eq!((list[0].min_count, list[0].max_count), (1, 1));
    // `mobsAt` without the fortress flag is the same list; the pick is a
    // pillager and consumes one draw (`WeightedList.getRandom`).
    assert_eq!(
        names(mobs_at::mobs_at(&cache, None, plains, MobCategory::Monster, pos, false)),
        vec!["minecraft:pillager"]
    );
    assert_eq!(
        mobs_at::random_mob_at(
            &cache,
            None,
            plains,
            MobCategory::Monster,
            pos,
            false,
            &mut LegacyRandomSource::new(SEED)
        )
        .map(|e| e.type_name()),
        Some("minecraft:pillager")
    );
    // No `creature` override in the outpost JSON: animals keep the biome list.
    assert_eq!(
        mobs_at::get_mobs_at(&cache, None, plains, MobCategory::Creature, pos),
        mob_spawns_for_biome(plains).mobs(MobCategory::Creature)
    );
}

/// `minecraft:monument` (`bounding_box: full`, seed 0 chunk 86,-12): guardians,
/// and the empty `axolotls` / `underground_water_creature` overrides turn those
/// categories off inside the monument.
#[test]
fn monument_position_spawns_guardians() {
    let (cache, mut driver) = overworld(0);
    let chunk = ChunkPos::new(86, -12);
    assert!(
        driver
            .started_structures(chunk)
            .iter()
            .any(|s| s == "minecraft:monument"),
        "seed 0 starts a monument in {chunk:?}"
    );
    let ocean = mc_data::synced::biome_id("minecraft:deep_ocean")
        .or_else(|| mc_data::synced::biome_id("minecraft:ocean"))
        .expect("an ocean biome");
    // `bounding_box: full`: any position of the start box answers the override.
    // The monument is a single structure with no template pieces to probe, so
    // the first covered position of the start chunk is used.
    let pos = covered_pos(&cache, &mut driver, chunk, MobCategory::Monster, ocean, (30, 70));
    assert!(
        mobs_at::structure_at(&cache, pos, "minecraft:monument"),
        "the monument's start box covers {pos:?}"
    );
    let list = mobs_at::get_mobs_at(&cache, None, ocean, MobCategory::Monster, pos);
    assert_eq!(names(list), vec!["minecraft:guardian"], "monument monsters");
    assert_eq!((list[0].min_count, list[0].max_count), (2, 4), "guardian counts");

    // The empty overrides: no entries, so nothing is picked and
    // `getRandom` draws nothing (`selector == null`).
    for category in [
        MobCategory::Axolotls,
        MobCategory::UndergroundWaterCreature,
    ] {
        assert!(
            mobs_at::get_mobs_at(&cache, None, ocean, category, pos).is_empty(),
            "the monument turns {category:?} off"
        );
        assert!(
            mobs_at::random_mob_at(
                &cache,
                None,
                ocean,
                category,
                pos,
                false,
                &mut LegacyRandomSource::new(SEED)
            )
            .is_none()
        );
    }
    // A category the monument does not override keeps the biome list.
    assert_eq!(
        mobs_at::get_mobs_at(&cache, None, ocean, MobCategory::Creature, pos),
        mob_spawns_for_biome(ocean).mobs(MobCategory::Creature)
    );
}

/// `minecraft:swamp_hut` (`bounding_box: piece`, seed 123456789 chunk 9,98):
/// the witch override for `monster` and the cat override for `creature`.
#[test]
fn swamp_hut_position_spawns_witches_and_cats() {
    let (cache, mut driver) = overworld(123456789);
    let chunk = ChunkPos::new(9, 98);
    assert!(
        driver
            .started_structures(chunk)
            .iter()
            .any(|s| s == "minecraft:swamp_hut"),
        "seed 123456789 starts a swamp hut in {chunk:?}"
    );
    let pos = piece_pos(&mut driver, chunk, "minecraft:swamp_hut", (-64, 200));
    let swamp = mc_data::synced::biome_id("minecraft:swamp").expect("swamp biome");
    assert_eq!(
        names(mobs_at::get_mobs_at(
            &cache,
            None,
            swamp,
            MobCategory::Monster,
            pos
        )),
        vec!["minecraft:witch"],
        "the hut overrides monsters with a witch"
    );
    assert_eq!(
        names(mobs_at::get_mobs_at(
            &cache,
            None,
            swamp,
            MobCategory::Creature,
            pos
        )),
        vec!["minecraft:cat"],
        "and creatures with a cat"
    );
    // `canSpawnMobAt`: the picked entry must be in the override list, and a
    // biome entry must not be.
    let witch = entry("minecraft:witch", 1, 1, 1);
    let sheep = entry("minecraft:sheep", 4, 4, 12);
    assert!(mobs_at::mob_list_contains(
        &cache,
        None,
        swamp,
        MobCategory::Monster,
        pos,
        false,
        &witch
    ));
    assert!(!mobs_at::mob_list_contains(
        &cache,
        None,
        swamp,
        MobCategory::Creature,
        pos,
        false,
        &sheep
    ));
}

/// A swamp hut's witch override answers for the piece box vanilla reads after `postProcess`, not the box the piece
/// was built with. `ScatteredFeaturePiece.updateAverageGroundHeight` moves `boundingBox` to the average ground height
/// (`ScatteredFeaturePiece`); `StructureManager.structureHasPieceAt` tests `piece.getBoundingBox()`
/// (`StructureManager`), which `getMobsAt` uses for `BoundingBoxType.PIECE` (`ChunkGenerator`).
/// The hut of seed 123456789 at chunk (9,98) moves from y 64..70 to y 69..75.
#[test]
fn swamp_hut_witches_follow_the_moved_piece_box() {
    let hut = registry::global().structure("minecraft:swamp_hut").expect("swamp hut");
    let witches = hut.settings.spawn_override(MobCategory::Monster).expect("monster override").spawns.as_ptr();
    let (cache, mut driver) = overworld(123456789);
    let chunk = ChunkPos::new(9, 98);
    driver.generate(chunk).unwrap_or_else(|e| panic!("generate {chunk:?}: {e}"));
    // The positions are picked under the start's lock, which is dropped before `get_mobs_at` takes it.
    let (live_pos, stale_pos) = {
        let shell = cache.shell(chunk).expect("generated chunk");
        let start = shell.starts.get("minecraft:swamp_hut").expect("swamp hut start").lock();
        let piece = start.piece_container.pieces().first().expect("swamp hut piece");
        let stale = *piece.get_bounding_box();
        let live = piece.live_bounding_box();
        assert_ne!(stale.min_y, live.min_y, "the hut's piece box moved by postProcess");
        // Only y moves (`move(0, dy, 0)`): the x and z of a column inside both boxes and this chunk.
        let x = (chunk.x << 4).max(live.min_x);
        let z = (chunk.z << 4).max(live.min_z);
        assert!(x <= live.max_x && z <= live.max_z, "the moved box covers a column of the chunk");
        // A y inside the live box and one inside the stale box only (the boxes are disjoint at the end the move leaves).
        let stale_y = if live.min_y > stale.min_y { stale.min_y } else { stale.max_y };
        (BlockPos::new(x, live.min_y, z), BlockPos::new(x, stale_y, z))
    };
    assert!(
        std::ptr::eq(mobs_at::get_mobs_at(&cache, None, 0, MobCategory::Monster, live_pos).as_ptr(), witches),
        "{live_pos:?} is inside the moved swamp hut piece, so its witch list applies"
    );
    assert!(
        !std::ptr::eq(mobs_at::get_mobs_at(&cache, None, 0, MobCategory::Monster, stale_pos).as_ptr(), witches),
        "{stale_pos:?} is only inside the unmoved box, which vanilla no longer tests"
    );
}
