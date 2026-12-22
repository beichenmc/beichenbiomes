//! POI sections leave memory with their chunk (`processChunkUnload` → `SectionStorage`): a chunk that unloads is written
//! when dirty, its sections are forgotten, and a reload reads back the same records.
//!
//! Vanilla anchors: `PoiManager.checkUnload`/`SectionStorage.unpackChunk` and `SectionStorage.tick` (`SectionStorage`);
//! `ChunkMap.processUnloads` drops the chunk's storage together with the chunk.

use std::path::{Path, PathBuf};

use beichen_world::poi::{Occupancy, PoiManager, poi_type};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;

/// A dir under the system temp dir, removed on drop (same shape as the other persistence tests).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("beichen-poi-unload-{}-{tag}", std::process::id()));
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

/// A chunk's worth of sections in the overworld range.
fn sections_per_chunk() -> usize {
    HeightRange::OVERWORLD.section_count()
}

/// A dirty chunk unloads: its records are written before its sections leave memory, and a reload finds them, with
/// the ticket state they had.
#[test]
fn poi_records_survive_an_unload_and_reload_of_their_chunk() {
    let dir = TempDir::new("reload");
    let range = HeightRange::OVERWORLD;
    let librarian = poi_type("minecraft:librarian").expect("librarian poi");
    let lectern_pos = BlockPos::new(20, 65, -8);
    let cp = ChunkPos::new(1, -1);

    let mut poi = PoiManager::new(dir.path(), range);
    assert!(poi.add(lectern_pos, librarian), "lectern record added");
    // Occupy the single ticket, so the persisted `free_tickets` (0) is what a reload must return.
    assert_eq!(
        poi.take(
            |t| t.name == "minecraft:librarian",
            |_, _| true,
            lectern_pos,
            8
        ),
        Some(lectern_pos),
        "ticket taken"
    );
    assert!(
        poi.is_resident(cp),
        "the chunk's POI is in memory before it unloads"
    );

    poi.unload_chunk(cp);
    assert!(
        !poi.is_resident(cp),
        "an unloaded chunk's POI is not resident"
    );
    // Drain the region write the unload queued; the next read then goes to disk.
    poi.flush_all();

    assert_eq!(
        poi.get_type(lectern_pos).map(|t| t.name),
        Some("minecraft:librarian"),
        "the record is read back after the unload"
    );
    assert_eq!(
        poi.take(
            |t| t.name == "minecraft:librarian",
            |_, _| true,
            lectern_pos,
            8
        ),
        None,
        "the persisted ticket state (occupied) comes back with the record"
    );
    assert!(
        poi.release(lectern_pos),
        "release re-opens the ticket after the reload"
    );
}

/// Every chunk that unloads takes its sections with it: memory returns to empty.
#[test]
fn storage_is_empty_after_every_loaded_chunk_unloads() {
    let dir = TempDir::new("empty");
    let range = HeightRange::OVERWORLD;
    let portal = poi_type("minecraft:nether_portal").expect("portal poi");
    let mut poi = PoiManager::new(dir.path(), range);

    // One record in each of eight chunks, spread over the level: each load brings in a chunk's full section column.
    let chunks: Vec<ChunkPos> = (0..8).map(|i| ChunkPos::new(i * 3, -i)).collect();
    for cp in &chunks {
        let pos = BlockPos::new(cp.x * 16 + 4, 70, cp.z * 16 + 4);
        assert!(poi.add(pos, portal), "portal record added in {cp:?}");
    }
    assert_eq!(
        poi.resident_sections(),
        chunks.len() * sections_per_chunk(),
        "every loaded chunk holds its sections"
    );

    for (done, cp) in chunks.iter().enumerate() {
        poi.unload_chunk(*cp);
        assert!(
            !poi.is_resident(*cp),
            "{cp:?} is not resident after it unloads"
        );
        assert_eq!(
            poi.resident_sections(),
            (chunks.len() - done - 1) * sections_per_chunk(),
            "the sections of {cp:?} left memory with it"
        );
    }
    assert_eq!(
        poi.resident_sections(),
        0,
        "storage is empty once every chunk has unloaded"
    );
    poi.flush_all();
}

/// A clean chunk (nothing changed since it was read) unloads without a region write, and a later query still answers
/// from disk: the records it had are unchanged.
#[test]
fn a_clean_chunk_unloads_and_its_records_still_answer_queries() {
    let dir = TempDir::new("clean");
    let range = HeightRange::OVERWORLD;
    let portal = poi_type("minecraft:nether_portal").expect("portal poi");
    let portal_pos = BlockPos::new(4, 70, 4);
    {
        let mut poi = PoiManager::new(dir.path(), range);
        assert!(poi.add(portal_pos, portal), "portal record added");
        poi.flush_all();
    }

    let mut poi = PoiManager::new(dir.path(), range);
    assert_eq!(
        poi.get_type(portal_pos).map(|t| t.name),
        Some("minecraft:nether_portal"),
        "read from disk"
    );
    poi.unload_chunk(ChunkPos::new(0, 0));
    assert_eq!(
        poi.resident_sections(),
        0,
        "the clean chunk's sections left memory"
    );
    poi.flush_all();
    assert_eq!(
        poi.find_closest(
            |t| t.name == "minecraft:nether_portal",
            BlockPos::new(0, 70, 0),
            40,
            Occupancy::Any
        ),
        Some(portal_pos),
        "the portal is found again after its chunk unloaded"
    );
}

/// A normal save makes a cold portal visible as soon as the last write to its region lands.
#[test]
fn normal_saves_release_cold_poi_reads_after_the_last_region_write() {
    use beichen_world::fswriter;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = TempDir::new("pending-writes");
    let range = HeightRange::OVERWORLD;
    let portal = poi_type("minecraft:nether_portal").expect("portal poi");
    let portal_pos = BlockPos::new(64, 70, 64);
    let mut poi = PoiManager::new(dir.path(), range);
    assert!(poi.add(portal_pos, portal));
    poi.flush_all(); // Seed the disk, then make the portal's chunk cold.
    poi.unload_chunk(ChunkPos::new(4, 4));

    assert!(poi.add(BlockPos::new(20, 70, 20), portal));
    assert!(poi.add(BlockPos::new(36, 70, 36), portal));
    // Queue both writes before either starts, then pause the writer between them. Dropping each
    // sender also releases its pause if the test panics.
    let (start, wait_to_start) = mpsc::channel::<()>();
    fswriter::submit(move || {
        let _ = wait_to_start.recv();
    });
    poi.tick(1);
    let (at_barrier, reached_barrier) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    fswriter::submit(move || {
        let _ = at_barrier.send(());
        let _ = held.recv();
    });
    poi.tick(1);
    drop(start);
    reached_barrier.recv_timeout(Duration::from_secs(10)).expect("the first region write finished");
    poi.tick(0);
    let search = |poi: &mut PoiManager| {
        poi.get_in_square(|t| t.name == portal.name, portal_pos, 0, Occupancy::Any)
    };
    assert!(search(&mut poi).is_empty(), "the second region write still holds cold reads");
    drop(release);

    // Do not poll prefetches or flush the POI manager: success here requires a synchronous
    // cold read, not installing the background read that the earlier search requested.
    assert!(fswriter::drain());
    poi.tick(0);
    assert_eq!(
        search(&mut poi).first().map(|&(pos, _)| pos),
        Some(portal_pos),
        "the completed saves must not suppress the cold portal search",
    );
}
