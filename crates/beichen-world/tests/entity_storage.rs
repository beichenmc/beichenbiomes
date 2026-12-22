//! `EntityStorage` (EntityStorage)
//! file-level port test: the `entities/` region set stores one
//! `{DataVersion, Position, Entities}` compound per chunk, entity compounds
//! survive byte-identically, and an empty chunk is *deleted*
//! (`IOWorker.STORE_EMPTY`).

use std::path::PathBuf;

use beichen_world::entityio::{
    chunk_entities_nbt, chunk_pos_tag, entity_dir, load_entity_chunk, parse_entities,
    save_entity_chunk,
};
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};
use mc_world::{ReadScratch, RegionCache};

/// A temp dir removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-entityio-{}-{}-{tag}",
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

/// A vanilla-shaped chicken compound (an id this build does not simulate) —
/// the fields a 26.1.2 world write produces.
fn chicken_nbt(y: f64) -> Compound {
    let mut c = Compound::new();
    c.put_str("id", "minecraft:chicken");
    c.insert(
        "Pos",
        Tag::List(List::from_vec(vec![
            Tag::Double(-133.0),
            Tag::Double(y),
            Tag::Double(-95.0),
        ])),
    );
    c.insert(
        "Motion",
        Tag::List(List::from_vec(vec![Tag::Double(0.0), Tag::Double(0.0), Tag::Double(0.0)])),
    );
    c.insert(
        "Rotation",
        Tag::List(List::from_vec(vec![Tag::Float(19.991127), Tag::Float(0.0)])),
    );
    c.put_double("fall_distance", 0.0);
    c.put_short("Fire", 0);
    c.put_short("Air", 300);
    c.put_bool("OnGround", false);
    c.put_bool("Invulnerable", false);
    c.put_int("PortalCooldown", 0);
    c.insert(
        "UUID",
        Tag::IntArray(vec![1502523424, 818237043, -1504287129, 1365639000]),
    );
    c.put_int("Age", 0);
    c.put_bool("AgeLocked", false);
    c.put_int("ForcedAge", 0);
    c.put_float("Health", 4.0);
    c.put_int("InLove", 0);
    c.put_str("variant", "minecraft:temperate");
    c.put_str("sound_variant", "minecraft:picky");
    c
}

/// Encode one entity compound (`write_named` needs a compound root, so the
/// tag is wrapped under a fixed key — every byte comparison uses it).
fn encode_entity(tag: &Compound) -> Vec<u8> {
    let mut root = Compound::new();
    root.insert("e", Tag::Compound(tag.clone()));
    let mut buf = Vec::new();
    mc_nbt::write_named("", &root, &mut buf).expect("encode");
    buf
}

/// Encode a whole stored chunk compound.
fn encode_chunk(tag: &Compound) -> Vec<u8> {
    let mut buf = Vec::new();
    mc_nbt::write_named("", tag, &mut buf).expect("encode");
    buf
}

#[test]
fn entity_chunk_round_trips_byte_identically() {
    let dir = TempDir::new("roundtrip");
    let edir = entity_dir(&dir.path().join("region"));
    std::fs::create_dir_all(&edir).expect("entity dir");
    let pos = ChunkPos::new(3, -7);

    let entities = vec![chicken_nbt(69.0), chicken_nbt(70.0)];
    let tag = chunk_entities_nbt(pos, entities.clone());
    // `EntityStorage.storeEntities`: `DataVersion` + `Position` + `Entities`.
    assert_eq!(tag.get_int("DataVersion"), Some(mc_world::DATA_VERSION));
    assert_eq!(tag.get("Position"), Some(&chunk_pos_tag(pos)));
    assert_eq!(
        parse_entities(&tag, pos).expect("decode").len(),
        2,
        "Entities list decodes"
    );

    let mut files = RegionCache::new(&edir);
    save_entity_chunk(&mut files, pos, Some(&encode_chunk(&tag)), None).expect("write");
    files.close_all();

    let mut files = RegionCache::new(&edir);
    let mut scratch = ReadScratch::new();
    let back = load_entity_chunk(&mut files, pos, &mut scratch)
        .expect("read")
        .expect("stored chunk");
    assert_eq!(back.len(), 2);
    // Byte-identical: the stored compound is re-emitted exactly.
    for (i, e) in back.iter().enumerate() {
        assert_eq!(
            encode_entity(e),
            encode_entity(&entities[i]),
            "entity {i} round-trip is byte-identical"
        );
    }
    // The region file lives under the dimension's `entities/` dir.
    assert!(edir.join(format!("r.{}.{}.mca", pos.x >> 5, pos.z >> 5)).is_file());

    // `STORE_EMPTY` (a null tag) deletes the entry.
    save_entity_chunk(&mut files, pos, None, None).expect("clear");
    assert!(load_entity_chunk(&mut files, pos, &mut scratch).expect("read").is_none());
    let empty_marker = chunk_entities_nbt(pos, Vec::new());
    assert_eq!(parse_entities(&empty_marker, pos).expect("decode").len(), 0);
}

#[test]
fn empty_dir_is_created_next_to_the_chunk_region_dir() {
    // `SimpleRegionStorage` is built from the same `storageFolderPath` for
    // `region` and `entities`.
    let dir = TempDir::new("dims");
    let region = dir.path().join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&region).expect("region dir");
    assert_eq!(
        entity_dir(&region),
        dir.path().join("dimensions/minecraft/overworld/entities")
    );
    // A legacy flat world (`<world>/region`) keeps the sibling layout.
    assert_eq!(entity_dir(&dir.path().join("region")), dir.path().join("entities"));
    // Missing region rows read as "no stored entities" (`emptyChunk`).
    let mut files = RegionCache::new(entity_dir(&region));
    assert!(
        load_entity_chunk(&mut files, ChunkPos::new(0, 0), &mut ReadScratch::new())
            .expect("read")
            .is_none()
    );
}

/// Write a stored entity file for `pos` holding one unmodelled chicken
/// compound (the payload a real world write produces). `world_dir` is the
/// overworld root that `World::open` takes: its chunk regions sit in `region/`
/// and its entities in the sibling `entities/` (`entityio::entity_dir`), the
/// dir the IO worker really reads.
fn write_stored_cow(world_dir: &std::path::Path, pos: ChunkPos) {
    let edir = entity_dir(&world_dir.join("region"));
    std::fs::create_dir_all(&edir).expect("entity dir");
    let mut files = RegionCache::new(&edir);
    let tag = chunk_entities_nbt(pos, vec![chicken_nbt(70.0)]);
    save_entity_chunk(&mut files, pos, Some(&encode_chunk(&tag)), None).expect("write");
    files.close_all();
}

/// S1 regression — the play server logged `entity chunk … unload deferred
/// (read still in flight)` in a loop and one `dropping duplicate UUID …
/// (PersistentEntitySectionManager.addEntityUuid)`.
///
/// An entity read in flight when its chunk is evicted must keep its
/// `ChunkLoadStatus` bookkeeping: `save_entity_chunk` refuses to overwrite a
/// file it has not read, so the deferred unload store waits for the response
/// — and dropping the `Pending` entry at eviction let the next load issue a
/// *second* read for the same file, whose response then re-instantiated UUIDs
/// the first incarnation still held live (the duplicate warning).
#[test]
fn pending_entity_read_survives_eviction_and_never_double_reads() {
    use beichen_world::state::EntityChunkState;

    let dir = TempDir::new("pendingretain");
    let pos = ChunkPos::new(4, 9);
    write_stored_cow(dir.path(), pos);

    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");
    // `PersistentEntitySectionManager.updateChunkStatus` → the read is queued
    // while the chunk is FRESH (nothing has consumed the payload yet).
    world.request_entities(pos);

    // Whatever the worker timing, the position must be tracked exactly once:
    // Pending in flight, or Loaded/empty once the read landed. Never absent.
    let tracked = |w: &beichen_world::World| {
        w.entity_chunks.contains_key(&pos) || w.entity_empty.contains(&pos)
    };
    assert!(tracked(&world), "the read is tracked after request_entities");
    let pending_before = world.entity_loads_pending();

    // `processChunkUnload` while the read is in flight: the eviction must not
    // erase the in-flight marker the deferred store waits on.
    world.forget_entities(pos);
    assert!(
        tracked(&world),
        "eviction must keep the in-flight read's bookkeeping (dropping it \
         allows a duplicate read for the same file)"
    );
    if pending_before > 0 {
        assert_eq!(
            world.entity_loads_pending(),
            pending_before,
            "eviction must not silently cancel the in-flight read"
        );
    }

    // The deferred store's precondition: until the response lands (or the
    // read is known unnecessary) `entities_loaded` must stay false, so the
    // store never overwrites a file it has not read.
    if pending_before > 0 {
        assert!(
            !world.entities_loaded(pos),
            "an in-flight read's file is not readable yet"
        );
    }

    // A re-load of the evicted position reuses the retained slot instead of
    // issuing a second read for the same file.
    world.request_entities(pos);
    if pending_before > 0 {
        assert_eq!(
            world.entity_loads_pending(),
            pending_before,
            "a re-load must not issue a duplicate entity read for the same chunk"
        );
    }

    // Drain the response: once it lands the read marker flips to LOADED, the
    // deferred store becomes possible, and the payload is handed over to the
    // chunk exactly once (on its next resident load).
    for _ in 0..2000 {
        if world.entity_loads_pending() == 0 && world.entities_loaded(pos) {
            break;
        }
        for resp in world.io.drain() {
            world.on_io_resp(resp);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        world.entities_loaded(pos),
        "the single read landed (deferred store precondition met)"
    );
    assert!(
        matches!(world.entity_chunks.get(&pos), Some(EntityChunkState::Loaded(_)))
            || world.entity_empty.contains(&pos),
        "exactly one load bookkeeping entry survives"
    );

    // Hand-over: request the chunk and count payload deliveries across its
    // install; a second reader (were the read duplicated) would deliver again.
    let mut deliveries = 0usize;
    for _ in 0..2000 {
        world.request_load(pos);
        let mut any = false;
        for resp in world.io.drain() {
            for rc in world.on_io_resp(resp) {
                if rc.pos == pos {
                    any = true;
                    if rc.entities.is_some() {
                        deliveries += 1;
                    }
                }
            }
        }
        if any && world.chunks.contains_key(&pos) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(world.chunks.contains_key(&pos), "the chunk became resident");
    assert_eq!(
        deliveries, 1,
        "the stored payload is delivered to exactly one resident load"
    );
    assert!(
        world.take_entities(pos).is_none_or(|left| left.is_empty()),
        "nothing is left to hand over (no second reader)"
    );
}


/// C2 regression — the live meetups soak logged
/// `entity chunk <pos> entity store still deferred after 600 retries — entity
/// read wedged?` (`crates/server/src/world/persist.rs:217`) for chunks that had
/// been generated fresh.
///
/// `IoResp::EntitiesLoaded` short-circuits on `generated_fresh`:
///
/// ```text
/// if self.generated_fresh.contains(&pos) { return ready; }
/// ```
///
/// That branch has no vanilla counterpart. `requestChunkLoad` stores PENDING
/// and queues the read (`PersistentEntitySectionManager`), and
/// `processPendingLoads` **unconditionally** writes LOADED for every answered
/// entry. Vanilla never discards a response: the generator
/// payload and the stored payload are merged by `addEntity`/`addEntityUuid`
/// which dedupes by UUID.
///
/// Returning early here is doubly wrong: it drops the landed payload (a stored
/// entity file for a chunk that re-generates is silently thrown away) and it
/// leaks the slot at `EntityChunkState::Pending` for ever. A slot stuck at
/// PENDING makes `entities_loaded` false permanently, so every eviction of the
/// chunk defers its store — `storeChunkSections`' `PENDING → return false`
///  — and `retry_deferred_unloads` retries it every tick,
/// which is exactly the 600-retry warning.
#[test]
fn entities_loaded_response_is_never_discarded_for_a_generated_chunk() {
    use beichen_world::state::EntityChunkState;

    let dir = TempDir::new("genwedge");
    let pos = ChunkPos::new(6, -3);
    write_stored_cow(dir.path(), pos);
    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");

    // The state the early return keys on: the position generated fresh. It is
    // set by the region miss that hands a chunk to the generator pool
    // (`state.rs` `on_io_resp`, `IoResp::Loaded`) and cleared only on eviction
    // or a save.
    world.generated_fresh.insert(pos);

    // `requestChunkLoad`: PENDING, read queued.
    world.request_entities(pos);
    assert!(
        matches!(world.entity_chunks.get(&pos), Some(EntityChunkState::Pending)),
        "the read is PENDING while in flight"
    );

    for _ in 0..4000 {
        for resp in world.io.drain() {
            world.on_io_resp(resp);
        }
        if world.entity_loads_pending() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    // `processPendingLoads` — unconditional LOADED.
    assert_eq!(
        world.entity_loads_pending(),
        0,
        "the answered read must not leave its slot PENDING (vanilla's \
         processPendingLoads always writes LOADED); a leaked Pending slot \
         wedges storeChunkSections and the deferred-unload retry loop"
    );
    assert!(
        world.entities_loaded(pos),
        "the chunk's entity status is LOADED, so an eviction may store it"
    );
    // The stored compound must survive: vanilla merges the generated and the
    // stored payloads and dedupes by UUID, it does not discard the file.
    let payload = world
        .take_entities(pos)
        .expect("the landed payload is handed over");
    assert_eq!(
        payload.len(),
        1,
        "the stored entity compound is handed to the chunk (not discarded)"
    );
}

/// The other half of the same bug — nothing is lost and nothing is doubled
/// when a generated chunk's payload and its on-disk payload meet. Vanilla
/// unions them by UUID: `addEntityUuid` refuses an already-known UUID
/// (`PersistentEntitySectionManager`) so a duplicate never becomes a
/// second live body, and a *distinct* stored entity is added like any other
/// load. Discarding the response (the old early return) drops that entity.
#[test]
fn generated_chunk_merges_the_stored_payload_by_uuid() {
    use beichen_world::state::{EntityChunkState, World};

    // Distinct identity: the generator's chicken plus a second stored one.
    let case = |tag: &str,
                stored_uuid: [i32; 4],
                expect: usize,
                why: &'static str| {
        let dir = TempDir::new(tag);
        let pos = ChunkPos::new(-2, 7);
        let edir = entity_dir(&dir.path().join("region"));
        std::fs::create_dir_all(&edir).expect("entity dir");
        let mut files = RegionCache::new(&edir);
        let mut stored = chicken_nbt(70.0);
        stored.insert("UUID", Tag::IntArray(stored_uuid.to_vec()));
        let nbt = chunk_entities_nbt(pos, vec![stored]);
        save_entity_chunk(&mut files, pos, Some(&encode_chunk(&nbt)), None).expect("write");
        files.close_all();

        let mut world: World = World::open(dir.path().to_path_buf(), None).expect("world");
        // The real order: `load_chunk` issues the read while the chunk is
        // FRESH (so the slot is PENDING and a read is really in flight) …
        world.request_entities(pos);
        assert!(
            matches!(world.entity_chunks.get(&pos), Some(EntityChunkState::Pending)),
            "{tag}: the read is in flight"
        );
        // … then the region miss sends the position to the generator, whose
        // payload `on_gen_resp` stores over the PENDING slot.
        world
            .entity_chunks
            .insert(pos, EntityChunkState::Loaded(vec![chicken_nbt(70.0)]));
        world.entity_empty.remove(&pos);
        world.generated_fresh.insert(pos);

        // The generator payload overwrote the PENDING slot, so "no reads
        // pending" is true before the response even lands — wait for the
        // response itself (the read is this test's only IO request).
        let mut processed = 0usize;
        for _ in 0..4000 {
            for resp in world.io.drain() {
                processed += 1;
                world.on_io_resp(resp);
            }
            if processed > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(processed, 1, "{tag}: the entity response was processed");
        let payload = world.take_entities(pos).expect("payload handed over");
        assert_eq!(payload.len(), expect, "{tag}: {why}");
    };

    // The stored compound is a different entity (different UUID): it must be
    // added next to the generator's one, not dropped.
    case(
        "genmerge-distinct",
        [1, 2, 3, 4],
        2,
        "a distinct stored entity is kept, the generator's one is not replaced",
    );
    // The stored compound is the same UUID as the generator's: deduped, so no
    // second live body (vanilla `addEntityUuid` refuses the known UUID).
    case(
        "genmerge-same",
        [1502523424, 818237043, -1504287129, 1365639000],
        1,
        "the stored copy of a known UUID is not added twice",
    );
}

/// C2 regression, second trigger — the one the meetups soak actually hit. That
/// world is `source = "region"` with no `generate_missing`, so
/// `generated_fresh` is never populated and the early return cannot be
/// involved; but the run still logged
/// `entity chunk <pos> entity store still deferred after 600 retries` for eight
/// distinct positions.
///
/// `request_entities` short-circuits on `entities_loaded`, and
/// `entities_loaded` answers true for a position in `entity_empty` — the
/// `emptyChunks` cache, which is the *stored file* state, not the current
/// session's `ChunkLoadStatus`. Vanilla keeps the two apart: an eviction
/// removes the `chunkLoadStatuses` entry (`processChunkUnload`,
/// `PersistentEntitySectionManager`), so the next
/// `ensureChunkQueuedForLoad` sees FRESH and re-reads.
/// `emptyChunks` only short-circuits the *write* of an empty chunk
/// (`EntityStorage.storeEntities`).
///
/// The port collapses them: after the first load of an empty chunk marks it
/// `entity_empty`, `forget_entities` (called for every evicted chunk) drops the
/// real status, and a later `request_entities` then finds "empty" and returns
/// without issuing a read. `entities_loaded` stays true, so the eviction that
/// follows does not defer — and the *host* store, which needs a fresh status
/// for the new incarnation, does: `storeChunkSections` finds the chunk with live
/// entities and no readable file, requests a read that `request_entities`
/// immediately swallows, and defers for ever. That is the 600-retry warning.
///
/// The fix is vanilla's: `entity_empty` is a hint that must not outlive the
/// eviction that ends the session which learned it.
#[test]
fn an_evicted_entity_status_is_not_reconstructed_from_the_empty_hint() {
    use beichen_world::state::EntityChunkState;

    let dir = TempDir::new("emptyhint");
    let pos = ChunkPos::new(2, 4);
    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");

    // First session: the chunk has no stored entity file, so the read answers
    // "empty" and the `emptyChunks` cache learns it.
    world.request_entities(pos);
    for _ in 0..4000 {
        for resp in world.io.drain() {
            world.on_io_resp(resp);
        }
        if world.entity_loads_pending() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        world.entity_empty.contains(&pos),
        "the first read found no stored entities (emptyChunks)"
    );

    // Eviction ends that session: the evicted chunk's status goes with it
    // (vanilla `processChunkUnload` → `chunkLoadStatuses.remove`).
    world.forget_entities(pos);

    // Second session: the chunk is loaded again. Vanilla's status is FRESH
    // here, so the read must be issued again — `request_entities` may not be
    // swallowed by the `emptyChunks` hint, because the host's store needs the
    // fresh status to write the new incarnation of the chunk.
    world.request_entities(pos);
    assert!(
        matches!(world.entity_chunks.get(&pos), Some(EntityChunkState::Pending)),
        "a re-load after eviction issues a fresh read (vanilla FRESH → \
         requestChunkLoad); short-circuiting on the empty hint leaves the host \
         store deferring forever, the 600-retry warning"
    );

    for _ in 0..4000 {
        for resp in world.io.drain() {
            world.on_io_resp(resp);
        }
        if world.entity_loads_pending() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        world.entity_loads_pending(),
        0,
        "the re-issued read landed (no PENDING slot left behind)"
    );
}

/// Pump the world's IO responses until `done` holds (bounded).
fn pump_until(world: &mut beichen_world::World, done: impl Fn(&beichen_world::World) -> bool) {
    for _ in 0..4000 {
        if done(world) {
            return;
        }
        for resp in world.io.drain() {
            world.on_io_resp(resp);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// A transient read error (EIO, EMFILE) does not mean "no stored entities": the slot stays PENDING and the read is retried, so the
/// stored entity is recovered and no store can overwrite it in the meantime. Before the fix the failure became `Loaded(empty)`
/// with `entity_empty` set, and the next store with live entities replaced the whole region entry.
#[test]
fn a_transient_entity_read_error_keeps_the_read_pending_and_recovers() {
    use beichen_world::chunkio::IoResp;
    use beichen_world::state::EntityChunkState;

    let dir = TempDir::new("transient");
    let pos = ChunkPos::new(4, 9);
    write_stored_cow(dir.path(), pos);
    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");
    // The slot a `request_entities` would have made; the injected error is the only response for it.
    world.entity_chunks.insert(pos, EntityChunkState::Pending);
    world.on_io_resp(IoResp::EntitiesLoaded { pos, entities: None, error: Some("EIO".into()) });

    assert!(
        matches!(world.entity_chunks.get(&pos), Some(EntityChunkState::Pending)),
        "a failed read keeps the slot pending while it is retried"
    );
    assert!(!world.entity_empty.contains(&pos), "a failed read is not recorded as an empty chunk");
    assert!(!world.entity_read_quarantined(pos), "one failed attempt is not quarantine");
    assert_eq!(world.entity_loads_pending(), 1, "the retry is in flight");

    pump_until(&mut world, |w| w.entities_loaded(pos));
    let payload = world.take_entities(pos).expect("the retried read landed");
    assert_eq!(payload.len(), 1, "the retried read recovers the stored entity");
}

/// A region entry that fails every read is quarantined after `ENTITY_READ_ATTEMPTS` reads, and no store writes it. The stored
/// bytes stay exactly as they were, even when the unloaded chunk has live entities (the write is dropped, never an empty
/// marker or a replacement).
#[test]
fn an_unreadable_entity_region_is_never_overwritten_by_a_store() {
    use beichen_world::state::ENTITY_READ_ATTEMPTS;
    use mc_world::RegionFile;

    let dir = TempDir::new("quarantine");
    let pos = ChunkPos::new(4, 9);
    let garbage = b"not an nbt compound at all".to_vec();
    let edir = entity_dir(&dir.path().join("region"));
    std::fs::create_dir_all(&edir).expect("entity dir");
    save_entity_chunk(&mut RegionCache::new(&edir), pos, Some(&garbage), None).expect("write the damaged entry");

    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");
    world.request_entities(pos);
    pump_until(&mut world, |w| w.entity_read_quarantined(pos));
    assert!(
        world.entity_read_quarantined(pos),
        "the entry failed {} reads and is quarantined",
        ENTITY_READ_ATTEMPTS
    );
    assert!(!world.entity_empty.contains(&pos), "an unreadable entry is not recorded as absent");
    assert!(world.entities_loaded(pos), "the chunk still loads, without the unreadable entries");

    // The unloaded chunk has a live entity: its store must not touch the damaged entry.
    world.save_entities(pos, Some(chunk_entities_nbt(pos, vec![chicken_nbt(70.0)])));
    world.io.flush_and_wait();
    beichen_world::fswriter::drain();

    let region = edir.join(format!("r.{}.{}.mca", pos.x >> 5, pos.z >> 5));
    let mut rf = RegionFile::open(&region, &edir, false).expect("the region file is still there");
    let mut scratch = ReadScratch::new();
    let stored = rf.read_chunk(pos, &mut scratch).expect("read").expect("the damaged entry is still stored");
    assert_eq!(stored.to_vec(), garbage, "the unreadable entry is byte-identical after the store");
}
