//! `PoiManager.sectionsToVillage` against the vanilla tracker's invariants:
//! the incremental `SectionDistanceTracker` (`DynamicGraphMinFixedPoint` over
//! the 26-neighborhood section grid, `PoiManager`'s `DistanceTracker`)
//! answers, for a node whose nearest section holding an OCCUPIED
//! `#minecraft:village` POI is at Chebyshev distance `d`:
//! - exactly `d` when `d <= 5` — the decrease wave
//!   (`SectionTracker.checkNeighborsAfterUpdate`) propagates while
//!   `level < levelCount - 2` = 5, so every node inside 5 sections is reached
//!   and settles at its true distance;
//! - 6 or 7 when `d >= 6` — never less: nodes beyond the wavefront read the
//!   `levels` default (7) unless the update machinery once stored a 6 there
//!   (a dissolved village's wake). `MoveThroughVillageGoal`'s
//!   `isCloseToVillage(pos, 6)` reads exactly this in vanilla
//!   (`MoveThroughVillageGoal`); every other caller uses 0/1/2.
//!
//! The brute force scans the resident records (`dump`), which is what the
//! tracker's oracle (`isVillageCenter`) sees, across adds, ticket
//! acquires/releases, removes and chunk unloads.
//!
//! Vanilla anchors: `PoiManager.sectionsToVillage` (`PoiManager`),
//! `SectionTracker` (`server/level/SectionTracker`),
//! `DynamicGraphMinFixedPoint` (`lighting/DynamicGraphMinFixedPoint`),
//! `ServerLevel.isVillage`/`isCloseToVillage` (`ServerLevel`).

use std::path::{Path, PathBuf};

use beichen_world::poi::{Occupancy, PoiManager, poi_type, sec_node};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("beichen-poi-tracker-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The minimum Chebyshev distance in section space from the query section to
/// any resident section that holds an occupied village-tagged POI (`i32::MAX`
/// when there is none). `dump` lists every resident record with its remaining
/// free tickets; `free != max` is `PoiRecord.isOccupied`.
fn brute_force_distance(poi: &PoiManager, qx: i32, qy: i32, qz: i32) -> i32 {
    let mut best = i32::MAX;
    for (pos, name, free) in poi.dump() {
        let max_tickets = poi_type(name).map(|t| t.max_tickets).unwrap_or(0);
        if !(beichen_world::poi::is_village(name) && free != max_tickets) {
            continue;
        }
        let d = ((pos.x >> 4) - qx)
            .abs()
            .max(((pos.y >> 4) - qy).abs())
            .max(((pos.z >> 4) - qz).abs());
        best = best.min(d);
    }
    best
}

/// A small deterministic PRNG (splitmix64) — no external dev-dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: i32) -> i32 {
        (self.next() % (n as u64)) as i32
    }
}

/// The village-tagged types this test scatters.
const VILLAGE_TYPES: &[&str] = &["minecraft:home", "minecraft:meeting", "minecraft:weaponsmith"];

/// Add `pos` as `ty` and occupy one ticket, so the section counts as a
/// village center (`PoiManager.isVillageCenter` reads OCCUPIED records).
/// Returns false when the position already holds a record or its tickets are
/// exhausted — the mutation then counts as a no-op (the brute force and the
/// tracker see the same store either way).
fn add_occupied(poi: &mut PoiManager, pos: BlockPos, name: &str) -> bool {
    let ty = poi_type(name).expect("poi type");
    if !poi.add(pos, ty) {
        return false;
    }
    poi.take(|t| t.name == name, |_, p| p == pos, pos, 8) == Some(pos)
}

/// The tracker honors the vanilla invariant over a battery of random layouts,
/// mutations and queries.
#[test]
fn tracker_matches_bruteforce_over_random_layouts() {
    let dir = TempDir::new("layouts");
    let range = HeightRange::OVERWORLD;
    let mut poi = PoiManager::new(dir.path(), range);
    let mut rng = Rng(0xBE1C_E4);

    // Live POI positions the mutations draw from (to remove/re-occupy).
    let mut live: Vec<BlockPos> = Vec::new();
    // Query sections: a cloud near the spread plus far-away probes.
    let mut queries: Vec<(i32, i32, i32)> = Vec::new();
    for _ in 0..40 {
        queries.push((rng.below(30) - 15, rng.below(8) + 2, rng.below(30) - 15));
    }
    queries.push((500, 4, -700));
    queries.push((0, 4, 0));

    for step in 0..600 {
        match rng.below(10) {
            // Scatter an occupied village POI.
            0..=3 => {
                let pos = BlockPos::new(
                    rng.below(240) - 120,
                    rng.below(100) + 40,
                    rng.below(240) - 120,
                );
                let name = VILLAGE_TYPES[(pos.x.unsigned_abs() as usize) % VILLAGE_TYPES.len()];
                add_occupied(&mut poi, pos, name);
                live.push(pos);
            }
            // Remove one live POI (`PoiManager.remove` → `setDirty`).
            4..=5 => {
                if !live.is_empty() {
                    let idx = rng.below(live.len() as i32) as usize;
                    let pos = live.swap_remove(idx);
                    poi.remove(pos);
                }
            }
            // Release a ticket: the record stops being OCCUPIED.
            6 => {
                if !live.is_empty() {
                    let idx = rng.below(live.len() as i32) as usize;
                    let pos = live[idx];
                    poi.release(pos);
                }
            }
            // Re-occupy a released POI.
            7 => {
                if !live.is_empty() {
                    let idx = rng.below(live.len() as i32) as usize;
                    let pos = live[idx];
                    for entry in poi.dump() {
                        if entry.0 == pos {
                            let _ = poi.take(
                                |t| t.name == entry.1,
                                |_, p| p == pos,
                                pos,
                                8,
                            );
                        }
                    }
                }
            }
            // Unload a random live POI's chunk.
            8 => {
                if !live.is_empty() {
                    let idx = rng.below(live.len() as i32) as usize;
                    let pos = live[idx];
                    let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                    if poi.is_resident(cp) {
                        poi.unload_chunk(cp);
                        // The records stay in `live`: a reload installs them
                        // again, exercising the `onSectionLoad` path.
                    }
                }
            }
            // Nothing: a pure query step.
            _ => {}
        }

        for &(qx, qy, qz) in &queries {
            let got = poi.sections_to_village(sec_node(qx, qy, qz));
            let d = brute_force_distance(&poi, qx, qy, qz);
            if d <= 5 {
                assert_eq!(
                    got, d,
                    "step {step}: sections_to_village({qx},{qy},{qz}) must be exact inside 5 sections (brute force {d})"
                );
            } else {
                assert!(
                    got >= 6,
                    "step {step}: sections_to_village({qx},{qy},{qz}) = {got} is a phantom village (brute force {d})"
                );
            }
        }
    }
}

/// Vanilla geometry anchor: the 26-neighborhood makes distances Chebyshev, so
/// a center at section (10, 4, 10) reads distance 0 there, 1 at (11, 5, 11)
/// (all three axes differ — Manhattan would read 3), exact out to 5, and at
/// least 6 beyond (a section at distance 6 that never saw an update event
/// reads the `levels` default 7).
#[test]
fn village_distance_is_chebyshev_in_section_space() {
    let dir = TempDir::new("chebyshev");
    let range = HeightRange::OVERWORLD;
    let mut poi = PoiManager::new(dir.path(), range);

    // Section (10, 4, 10) center-ish position.
    let pos = BlockPos::new(10 * 16 + 8, 4 * 16 + 8, 10 * 16 + 8);
    add_occupied(&mut poi, pos, "minecraft:meeting");

    assert_eq!(poi.sections_to_village(sec_node(10, 4, 10)), 0, "the center reads 0");
    assert_eq!(
        poi.sections_to_village(sec_node(11, 5, 11)),
        1,
        "all three axes differ by 1: Chebyshev 1 (Manhattan would be 3)"
    );
    assert_eq!(poi.sections_to_village(sec_node(15, 4, 10)), 5, "the wavefront reaches 5 exactly");
    assert!(
        poi.sections_to_village(sec_node(16, 4, 10)) >= 6,
        "beyond the wavefront reads 6 or 7, never a phantom short distance"
    );
    assert!(
        poi.sections_to_village(sec_node(17, 4, 10)) >= 6,
        "distance 7 reads 6 or 7"
    );

    // Removing the meeting POI dissolves the village: nothing inside the old
    // influence may keep reading a live-village distance.
    poi.remove(pos);
    assert!(
        poi.sections_to_village(sec_node(10, 4, 10)) >= 6,
        "the dissolved center no longer reads 0"
    );
    assert!(
        poi.sections_to_village(sec_node(11, 5, 11)) >= 6,
        "the dissolved neighbor settles out of the village"
    );
    assert!(
        poi.sections_to_village(sec_node(13, 4, 10)) >= 6,
        "the dissolved wavefront is gone"
    );
}

/// Only OCCUPIED records count (`isVillageCenter` uses `Occupancy.IS_OCCUPIED`):
/// an unclaimed bed in the section is not a village center, so nothing inside
/// five sections of it may read a live-village distance.
#[test]
fn an_unclaimed_village_poi_is_not_a_center() {
    let dir = TempDir::new("occupied");
    let range = HeightRange::OVERWORLD;
    let mut poi = PoiManager::new(dir.path(), range);
    let home = poi_type("minecraft:home").expect("home poi");
    let pos = BlockPos::new(8, 72, 8);
    assert!(poi.add(pos, home));

    assert!(
        poi.sections_to_village(sec_node(0, 4, 0)) >= 6,
        "the free bed's section is not a village"
    );
    assert!(
        poi.sections_to_village(sec_node(1, 4, 0)) >= 6,
        "and neither is its neighbor"
    );

    // Claim the ticket: the section becomes a center, the neighbor distance 1.
    assert_eq!(
        poi.take(|t| t.name == "minecraft:home", |_, _| true, pos, 8),
        Some(pos)
    );
    assert_eq!(poi.sections_to_village(sec_node(0, 4, 0)), 0, "occupied now: center");
    assert_eq!(poi.sections_to_village(sec_node(1, 4, 0)), 1, "neighbor at 1");

    // Release again: back to no village.
    assert!(poi.release(pos));
    assert!(
        poi.sections_to_village(sec_node(0, 4, 0)) >= 6,
        "released: no village center any more"
    );
}

/// `get_in_square` still answers the same occupancy-filtered view the raid
/// logic reads — a regression net that the tracker wiring did not disturb the
/// record store itself.
#[test]
fn the_record_store_is_unaffected_by_the_tracker() {
    let dir = TempDir::new("store");
    let range = HeightRange::OVERWORLD;
    let mut poi = PoiManager::new(dir.path(), range);
    let meeting = poi_type("minecraft:meeting").expect("meeting poi");
    let pos = BlockPos::new(24, 70, -40);
    assert!(poi.add(pos, meeting));
    let found = poi.get_in_square(
        |t| beichen_world::poi::is_village(t.name),
        pos,
        8,
        Occupancy::Any,
    );
    assert_eq!(found.len(), 1, "the record is found in the square");
}
