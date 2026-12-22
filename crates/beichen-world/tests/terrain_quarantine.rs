//! Terrain quarantine: a present-but-unreadable stored chunk (here a
//! destroyed zlib stream) must fail closed — typed failure, no
//! generation over it, and its on-disk bytes byte-identical after every
//! save path (explicit save, autosave/shutdown save, direct worker
//! saves, entity saves, pregen probes). A clean miss still generates.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use beichen_world::chunkgen::GenerateSpec;
use beichen_world::chunkio::{ChunkIo, IoResp};
use beichen_world::state::IoBudget;
use beichen_world::ticks::WorldTicks;
use beichen_world::World;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::anvil::TerrainFailureCategory;
use mc_world::chunk::HeightRange;
use mc_world::Chunk;

/// A temp dir removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-terrain-quarantine-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn overworld_spec() -> GenerateSpec {
    GenerateSpec::overworld(
        7,
        1,
        None,
        None,
        mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
        64 * 1024 * 1024,
        None,
    )
}

/// Store one valid chunk at `pos` in `region_dir` via a raw `RegionFile`
/// (`ChunkStore::open` resolves its region dir by looking for an existing
/// `.mca`, which a fresh dir does not have yet).
fn store_valid_chunk(region_dir: &Path, pos: ChunkPos) {
    let chunk = Chunk::new(pos, HeightRange::OVERWORLD);
    let mut nbt = Vec::new();
    mc_world::write_chunk_nbt_bytes(&chunk, &mut nbt).expect("chunk encodes");
    let rk = (pos.x >> 5, pos.z >> 5);
    let path = region_dir.join(format!("r.{}.{}.mca", rk.0, rk.1));
    let mut rf = mc_world::RegionFile::open(&path, region_dir, true).expect("region opens");
    rf.write_chunk(pos, &nbt).expect("chunk writes");
    rf.close().expect("region closes");
}

/// Destroy the compressed stream of the chunk at `pos` in its region
/// file (every payload byte right after the 5-byte framing header).
fn corrupt_chunk_stream(region_dir: &Path, pos: ChunkPos) {
    let rk = (pos.x >> 5, pos.z >> 5);
    let path = region_dir.join(format!("r.{}.{}.mca", rk.0, rk.1));
    let mut bytes = std::fs::read(&path).expect("region file exists");
    let idx = ((pos.x & 31) as usize) + ((pos.z & 31) as usize) * 32;
    let word = i32::from_be_bytes(bytes[idx * 4..idx * 4 + 4].try_into().unwrap());
    let sector = ((word >> 8) & 0xFF_FFFF) as usize;
    assert!(sector >= 2, "chunk must occupy a data sector, word={word:#x}");
    let start = sector * 4096 + 5;
    for b in &mut bytes[start..start + 35] {
        *b = 0xFF;
    }
    std::fs::write(&path, &bytes).expect("corruption lands");
}

/// Stone fingerprint for the repaired chunk written by
/// `repair_with_new_layout`.
fn repaired_block_ok(chunk: &Chunk, pos: ChunkPos) -> bool {
    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    chunk.get_block(BlockPos::new(pos.x * 16 + 1, 64, pos.z * 16 + 1)) == stone
}

fn stone_chunk(pos: ChunkPos, y: i32) -> Chunk {
    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
    chunk.set_block(BlockPos::new(pos.x * 16 + 1, y, pos.z * 16 + 1), stone);
    chunk
}

/// Repair the region file in place with a fresh layout: the neighbour
/// is written first, so `pos`'s record lands in different sectors than
/// the damaged entry a worker may have cached. A re-read through the
/// stale handle returns the neighbour's record (coordinate mismatch)
/// instead of the repaired chunk.
fn repair_with_new_layout(region_dir: &Path, pos: ChunkPos) {
    let rk = (pos.x >> 5, pos.z >> 5);
    let tmp = region_dir.join("r.repair.mca");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut rf = mc_world::RegionFile::open(&tmp, region_dir, true).expect("repair region opens");
        let neighbour = ChunkPos::new(pos.x + 1, pos.z);
        let mut bytes = Vec::new();
        mc_world::write_chunk_nbt_bytes(&stone_chunk(neighbour, 70), &mut bytes).unwrap();
        rf.write_chunk(neighbour, &bytes).unwrap();
        let mut bytes = Vec::new();
        mc_world::write_chunk_nbt_bytes(&stone_chunk(pos, 64), &mut bytes).unwrap();
        rf.write_chunk(pos, &bytes).unwrap();
        rf.close().unwrap();
    }
    let bytes = std::fs::read(&tmp).unwrap();
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(region_dir.join(format!("r.{}.{}.mca", rk.0, rk.1)), bytes).unwrap();
}

/// Drive a world's IO + generator queues until `done` or the deadline.
fn drive_world<F: Fn(&World) -> bool>(w: &mut World, done: F) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        w.begin_io_tick();
        let mut budget = IoBudget::unlimited(64);
        while let Some(resp) = w.next_io_resp(&mut budget) {
            w.on_io_resp(resp);
        }
        if let Some(response) = w.next_gen_resp(&mut budget, Duration::ZERO) {
            w.on_gen_resp(response);
        }
        if done(w) {
            return;
        }
        assert!(Instant::now() < deadline, "world drive timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn corrupt_terrain_is_quarantined_and_bytes_survive_every_save_path() {
    let tmp = TempDir::new("world");
    let dir = tmp.path().to_path_buf();
    let region = dir.join("region");
    std::fs::create_dir_all(&region).unwrap();
    let pos = ChunkPos::new(2, 3);
    store_valid_chunk(&region, pos);
    corrupt_chunk_stream(&region, pos);
    let region_file = region.join("r.0.0.mca");
    let corrupted_bytes = std::fs::read(&region_file).unwrap();
    let entity_file = dir.join("entities").join("r.0.0.mca");
    let entity_bytes_before = std::fs::read(&entity_file).ok();

    let mut w = World::open(dir.clone(), Some(overworld_spec())).expect("generate world opens");
    w.request_load(pos);
    drive_world(&mut w, |w| w.terrain_quarantined(pos));

    // Diagnostic record: dimension/coords/category/file/timestamp.
    let record = w.terrain_quarantine_record(pos).expect("quarantine record");
    assert_eq!(record.dimension, "minecraft:overworld");
    assert_eq!(record.pos, pos);
    assert_eq!(record.category, TerrainFailureCategory::CorruptCompressed);
    assert!(record.file.ends_with("r.0.0.mca"), "file: {}", record.file.display());
    assert!(record.detected_unix_seconds > 0);
    assert_eq!(w.terrain_quarantined_positions(), vec![pos]);

    // No generation happened: the resident chunk is the never-written
    // stand-in (all sections absent), not generated terrain.
    let resident = w.chunk(pos).expect("stand-in installed");
    assert!(resident.chunk.replaceable, "quarantined stand-in must be replaceable (never saved)");
    assert!(
        resident.chunk.sections.iter().all(|s| s.is_none()),
        "a generated chunk would have terrain sections; the stand-in must be empty"
    );

    // A fresh generation answer racing the quarantine is dropped,
    // not installed.
    let ready = w.on_gen_resp(beichen_world::chunkgen::GenResp::Generated {
        chunk: Chunk::new(pos, HeightRange::OVERWORLD),
        entities: Vec::new(),
        spawn_biome: 0,
    });
    assert!(ready.is_empty(), "generated chunk for a quarantined pos must not install");

    // Pregen refuses to claim/generate the position.
    assert!(!w.pregen_probe(pos, true), "pregen probe on a quarantined pos queues nothing");
    assert!(!w.is_loading(pos));

    // Explicit save refuses...
    let ticks = WorldTicks::with_seed(0, 0);
    if let Some(lc) = w.chunk_mut(pos) {
        lc.chunk.set_dirty(true);
    }
    assert!(!w.save_chunk(pos, &ticks), "save_chunk on a quarantined pos refuses");

    // ...the shutdown/autosave save path writes nothing...
    w.save_dirty(&ticks);

    // ...an entity save writes nothing...
    let mut tag = mc_nbt::Compound::new();
    tag.put_str("id", "minecraft:chicken");
    w.save_entities(pos, Some(tag));
    let kept = w.io.flush_and_wait();
    for resp in kept {
        w.on_io_resp(resp);
    }

    // ...and even a save queued straight on the IO worker (bypassing the
    // tick-thread guards) is refused worker-side in both the single and
    // batched paths.
    let mut replacement = Chunk::new(pos, HeightRange::OVERWORLD);
    replacement.set_dirty(true);
    w.io.save_owned(pos, Box::new(replacement));
    let mut replacement = Chunk::new(pos, HeightRange::OVERWORLD);
    replacement.set_dirty(true);
    w.io.save_owned(pos, Box::new(replacement));
    let mut replacement = Chunk::new(pos, HeightRange::OVERWORLD);
    replacement.set_dirty(true);
    w.io.save_owned(pos, Box::new(replacement));
    let kept = w.io.flush_and_wait();
    let refusals = kept
        .iter()
        .filter(|r| matches!(r, IoResp::Saved { pos: p, error: Some(e) } if *p == pos && e.contains("terrain-quarantined")))
        .count();
    assert_eq!(refusals, 3, "every worker save for the quarantined pos refused");
    for resp in kept {
        w.on_io_resp(resp);
    }

    // The corrupted entry (and the entity entry) are byte-identical.
    assert_eq!(
        std::fs::read(&region_file).unwrap(),
        corrupted_bytes,
        "stored terrain bytes must be unchanged after every save path"
    );
    assert_eq!(
        std::fs::read(&entity_file).ok(),
        entity_bytes_before,
        "stored entity bytes must be unchanged"
    );
    assert!(w.terrain_quarantined(pos));
}

#[test]
fn clean_miss_still_generates_and_is_not_quarantined() {
    let tmp = TempDir::new("fresh");
    let mut w = World::open(tmp.path().to_path_buf(), Some(overworld_spec())).expect("generate world opens");
    let pos = ChunkPos::new(1, 1);
    w.request_load(pos);
    drive_world(&mut w, |w| {
        w.chunk(pos)
            .is_some_and(|lc| lc.chunk.sections.iter().any(|s| s.is_some()))
    });
    assert!(!w.terrain_quarantined(pos), "a clean miss generating fresh terrain is not quarantined");
    assert!(w.terrain_quarantine_record(pos).is_none());
}

#[test]
fn worker_quarantines_failed_load_until_repair_then_recovers() {
    let tmp = TempDir::new("worker");
    let dir = tmp.path().to_path_buf();
    let region = dir.join("region");
    std::fs::create_dir_all(&region).unwrap();
    let pos = ChunkPos::new(0, 0);
    store_valid_chunk(&region, pos);
    let region_file = region.join("r.0.0.mca");
    let good_bytes = std::fs::read(&region_file).unwrap();

    let io = ChunkIo::spawn(dir, 1, HeightRange::OVERWORLD);
    let collect = |io: &ChunkIo, done: &dyn Fn(&IoResp) -> bool| -> Vec<IoResp> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut out = Vec::new();
        loop {
            for resp in io.drain() {
                let hit = done(&resp);
                out.push(resp);
                if hit {
                    return out;
                }
            }
            assert!(Instant::now() < deadline, "worker drive timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // A clean load first: the valid entry reads fine.
    io.load(pos, false);
    let resps = collect(&io, &|r| matches!(r, IoResp::Loaded { pos: p, .. } if *p == pos));
    assert!(
        matches!(resps.last(), Some(IoResp::Loaded { chunk: Some(_), error: None, .. })),
        "valid entry must load"
    );

    // Corrupt the stream on disk; the next load is a typed permanent
    // failure, strictly apart from a clean miss.
    corrupt_chunk_stream(&region, pos);
    let corrupted_bytes = std::fs::read(&region_file).unwrap();
    io.load(pos, false);
    let resps = collect(&io, &|r| matches!(r, IoResp::Loaded { error: Some(_), .. }));
    match resps.last() {
        Some(IoResp::Loaded { chunk: None, error: Some(f), .. }) => {
            assert_eq!(f.category, TerrainFailureCategory::CorruptCompressed);
            assert!(f.is_permanent());
            assert_eq!(f.pos, pos);
        }
        _ => panic!("corrupt entry must be a typed failure"),
    }

    // Saves queued behind the failed load are refused worker-side, and
    // the corrupted bytes survive untouched.
    let mut replacement = Chunk::new(pos, HeightRange::OVERWORLD);
    replacement.set_dirty(true);
    io.save_owned(pos, Box::new(replacement));
    let _ = io.flush_and_wait();
    assert_eq!(std::fs::read(&region_file).unwrap(), corrupted_bytes, "refused save left bytes unchanged");

    // Repair in place: the next load re-reads the disk entry, succeeds,
    // and lifts the worker quarantine (saves work again).
    std::fs::write(&region_file, &good_bytes).unwrap();
    io.load(pos, false);
    let resps = collect(&io, &|r| matches!(r, IoResp::Loaded { pos: p, .. } if *p == pos));
    assert!(
        matches!(resps.last(), Some(IoResp::Loaded { chunk: Some(_), error: None, .. })),
        "repaired entry must load again"
    );
    let mut replacement = Chunk::new(pos, HeightRange::OVERWORLD);
    replacement.set_dirty(true);
    io.save_owned(pos, Box::new(replacement));
    let resps = collect(&io, &|r| matches!(r, IoResp::Saved { pos: p, .. } if *p == pos));
    assert!(
        matches!(resps.last(), Some(IoResp::Saved { error: None, .. })),
        "save after repair must succeed"
    );
    io.shutdown();
}

/// The worker's cached region handle predates an in-place repair that
/// rewrote the layout: the re-read after quarantine must invalidate the
/// handle, or it follows stale sector offsets into the neighbour's
/// record (or void) instead of the repaired chunk.
#[test]
fn worker_rereads_repaired_new_layout_after_invalidation() {
    let tmp = TempDir::new("worker-new-layout");
    let dir = tmp.path().to_path_buf();
    let region = dir.join("region");
    std::fs::create_dir_all(&region).unwrap();
    let pos = ChunkPos::new(0, 0);
    store_valid_chunk(&region, pos);

    let io = ChunkIo::spawn(dir, 1, HeightRange::OVERWORLD);
    let collect = |io: &ChunkIo, done: &dyn Fn(&IoResp) -> bool| -> Vec<IoResp> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut out = Vec::new();
        loop {
            for resp in io.drain() {
                let hit = done(&resp);
                out.push(resp);
                if hit {
                    return out;
                }
            }
            assert!(Instant::now() < deadline, "worker drive timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    corrupt_chunk_stream(&region, pos);
    io.load(pos, false);
    let resps = collect(&io, &|r| matches!(r, IoResp::Loaded { pos: p, .. } if *p == pos));
    assert!(
        matches!(resps.last(), Some(IoResp::Loaded { chunk: None, error: Some(_), .. })),
        "corrupt entry must fail closed on the worker"
    );

    repair_with_new_layout(&region, pos);
    io.load(pos, false);
    let resps = collect(&io, &|r| matches!(r, IoResp::Loaded { pos: p, .. } if *p == pos));
    match resps.last() {
        Some(IoResp::Loaded { chunk: Some(chunk), error: None, .. }) => {
            assert!(repaired_block_ok(chunk, pos), "repaired chunk (not the neighbour's record) loads after invalidation");
        }
        _ => panic!("repaired entry must load as a clean success"),
    }
    io.shutdown();
}

#[test]
fn quarantined_standin_clear_drops_standin_and_loads_repair() {
    let tmp = TempDir::new("world-clear-standin");
    let dir = tmp.path().to_path_buf();
    let region = dir.join("region");
    std::fs::create_dir_all(&region).unwrap();
    let pos = ChunkPos::new(2, 3);
    store_valid_chunk(&region, pos);
    corrupt_chunk_stream(&region, pos);

    let mut w = World::open(dir.clone(), Some(overworld_spec())).expect("generate world opens");
    w.request_load(pos);
    drive_world(&mut w, |w| w.terrain_quarantined(pos));
    assert!(
        w.chunk(pos).is_some_and(|lc| lc.chunk.replaceable),
        "quarantined stand-in is resident before the clear"
    );

    repair_with_new_layout(&region, pos);
    assert!(w.clear_terrain_quarantine(pos), "clear drops the resident stand-in instead of failing");
    drive_world(&mut w, |w| {
        !w.terrain_quarantined(pos)
            && w.chunk(pos).is_some_and(|lc| !lc.chunk.replaceable && repaired_block_ok(&lc.chunk, pos))
    });
    assert!(!w.terrain_quarantined(pos));
}

#[test]
fn evicted_standin_revisit_rereads_repaired_entry() {
    let tmp = TempDir::new("world-revisit");
    let dir = tmp.path().to_path_buf();
    let region = dir.join("region");
    std::fs::create_dir_all(&region).unwrap();
    let pos = ChunkPos::new(5, 5);
    store_valid_chunk(&region, pos);
    corrupt_chunk_stream(&region, pos);

    let mut w = World::open(dir.clone(), Some(overworld_spec())).expect("generate world opens");
    w.request_load(pos);
    drive_world(&mut w, |w| w.terrain_quarantined(pos));
    // Evict the stand-in (as the unload sweep does), then revisit after
    // an in-place repair: the revisit must re-read the entry, not leave
    // the position void behind the quarantine early-return.
    w.chunks.remove(&pos);
    assert!(w.chunk(pos).is_none() && w.terrain_quarantined(pos));

    repair_with_new_layout(&region, pos);
    w.request_load(pos);
    drive_world(&mut w, |w| {
        !w.terrain_quarantined(pos)
            && w.chunk(pos).is_some_and(|lc| !lc.chunk.replaceable && repaired_block_ok(&lc.chunk, pos))
    });
    assert!(!w.terrain_quarantined(pos));
}
