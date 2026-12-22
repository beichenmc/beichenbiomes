//! The running world's region reader (`RegionOldChunks`, `old_chunks.rs`) against the chunk IO's
//! rewrites: the generator threads read old chunks while the IO workers save the chunks the level
//! generates and edits. A read must see the region header the last write produced — a store kept
//! across reads holds the sector offsets it read at open, and a rewrite moves records and frees
//! their old sectors for reuse, so a cached read returns a neighbour's record or nothing.
//!
//! Vanilla never has this hazard: `RegionFileStorage` keeps one cached `RegionFile` per region
//! for reads and writes alike (RegionFileStorage), and `IOWorker` runs both on one
//! consecutive executor (IOWorker), so a read always sees the latest offsets.

use std::path::PathBuf;

use beichen_world::old_chunks::RegionOldChunks;
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_world::anvil::RegionFile;
use mc_world::chunk::{BlendingPacked, HeightRange};
use mc_world::{Chunk, ChunkStore};
use mc_worldgen::old_chunks::OldChunkSource;

const RANGE: HeightRange = HeightRange::OVERWORLD;
const POS: ChunkPos = ChunkPos::new(1, 1);

/// A temp dir removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-old-chunks-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // `ChunkStore::open` resolves `<dir>/region` (no `.mca` files yet to detect), as the
        // chunkgen structure-reload test does.
        std::fs::create_dir_all(dir.join("region")).expect("temp region dir");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A stored old chunk: `blending_data` makes it old (`IOWorker.isOldChunk`), the stone column at
/// local (0, 0) from `y` upward is its fingerprint (`BlendingData.calculateData` reads the blocks).
fn old_chunk(pos: ChunkPos, min_section: i32, y: i32) -> Chunk {
    let mut chunk = Chunk::new(pos, RANGE);
    chunk.blending = Some(BlendingPacked {
        min_section,
        max_section: min_section + 1,
        heights: None,
        extra: mc_nbt::Compound::new(),
    });
    let stone = Block::from_name("minecraft:stone").expect("stone").default_state();
    for yy in y..RANGE.min_y + RANGE.height as i32 {
        chunk.set_block(BlockPos::new(pos.x * 16, yy, pos.z * 16), stone);
    }
    chunk
}

/// The stored record's section span — the fingerprint a stale read gets wrong when the rewrite
/// moved the record to other sectors. Both chunks' old bits are set by the first read (vanilla's
/// `getOrCreateOldDataForRegion` caches them the same way); the reads behind the bits are what
/// must see the rewrites.
fn span(source: &RegionOldChunks, pos: ChunkPos) -> Option<(i32, i32)> {
    source.stored_old_chunk(pos).map(|c| (c.min_section, c.max_section))
}

#[test]
fn old_chunk_reads_see_later_rewrites_of_their_region() {
    // The IO workers rewrite region files while generation reads them. The rewrite of POS grows
    // its record, so it moves to fresh sectors and frees the old ones; the neighbour's write then
    // reuses them. A read through offsets cached before the rewrites returns the neighbour's
    // record for POS.
    let dir = TempDir::new("rewrite");
    {
        let mut store = ChunkStore::open(&dir.0, RANGE).unwrap();
        store.save(&mut old_chunk(POS, -4, 0)).unwrap();
        store.save(&mut old_chunk(ChunkPos::new(POS.x + 1, POS.z), 3, 64)).unwrap();
        store.flush().unwrap();
    }
    let source = RegionOldChunks::open(&dir.0, RANGE).unwrap();
    assert_eq!(span(&source, POS), Some((-4, -3)));
    {
        // As the IO worker does: one open store serves both writes (`chunkio::save_chunk`).
        let mut store = ChunkStore::open(&dir.0, RANGE).unwrap();
        store.save(&mut old_chunk(POS, -2, -32)).unwrap();
        store.save(&mut old_chunk(ChunkPos::new(POS.x + 1, POS.z), 3, 96)).unwrap();
        store.flush().unwrap();
    }
    assert_eq!(span(&source, POS), Some((-2, -1)), "POS reads its rewritten record, not the neighbour's");
    // The blending view reads the same fresh bytes: the rewritten column starts at y -32.
    let stored = source.stored_old_chunk(POS).expect("rewritten old chunk");
    let stone = Block::from_name("minecraft:stone").expect("stone").default_state();
    assert_eq!(stored.content.block_state(POS.x * 16, -32, POS.z * 16), stone);
}

#[test]
fn region_bitmap_agrees_with_full_chunk_load() {
    let temp = TempDir::new("old-bitmap");
    let dir = temp.0.join("region");
    let mut region = RegionFile::open(&dir.join("r.-1.0.mca"), &dir, true).unwrap();
    let at = |x| ChunkPos::new(-32 + x, 1);
    let nbt = mc_world::chunk_to_nbt(&old_chunk(at(0), -4, 0));
    let mut current = nbt.clone();
    current.remove("blending_data");
    let mut legacy = current.clone();
    legacy.put_int("DataVersion", 4790);
    // A real 4790 record predates the lowercase 26.4 terrain key.
    let status = legacy.remove("status").unwrap();
    legacy.insert("Status", status);
    // Slot 2 (`at(2)`) stores the legacy record: its embedded coordinates
    // must be the slot's true position, or the full load rightly rejects
    // it as another chunk's record (`decode_stored_chunk` validation).
    legacy.put_int("xPos", at(2).x);
    legacy.put_int("zPos", at(2).z);
    let mut corrupt = nbt.clone();
    let mut section = Compound::new();
    section.put_byte("Y", 0);
    section.put_compound("block_states", Compound::new()); // empty palette: full load fails
    corrupt.insert("sections", Tag::List(List(vec![Tag::Compound(section)])));
    for (i, tag) in [&nbt, &current, &legacy, &corrupt].into_iter().enumerate() {
        let mut bytes = Vec::new();
        mc_nbt::write_named("", tag, &mut bytes).unwrap();
        region.write_chunk(at(i as i32), &bytes).unwrap();
        let keys = ["DataVersion", "blending_data"];
        let (_, dom) = mc_nbt::read_named(&bytes).unwrap();
        assert_eq!(
            mc_nbt::binary::read_named_fields(&bytes, keys).unwrap(),
            keys.map(|key| dom.get(key).cloned()),
        );
    }
    region.close().unwrap();

    let source = RegionOldChunks::open(&temp.0, RANGE).unwrap();
    let mut full = ChunkStore::open(&temp.0, RANGE).unwrap();
    for (i, &expected) in [true, false, true, false, false].iter().enumerate() {
        let pos = at(i as i32);
        let loaded = full.load(pos).ok().flatten().is_some_and(|c| c.blending.is_some());
        assert_eq!(source.is_old_chunk(pos), loaded, "slot {i}");
        assert_eq!(loaded, expected, "fixture {i}");
    }
}

#[test]
#[ignore = "requires a vanilla Anvil region in BEICHEN_OLD_WORLD/r.-1.0.mca"]
fn projection_matches_dom_on_vanilla_chunk_nbt() {
    let dir = PathBuf::from(std::env::var_os("BEICHEN_OLD_WORLD").expect("vanilla region directory"));
    let mut region = RegionFile::open(&dir.join("r.-1.0.mca"), &dir, false).unwrap();
    let mut scratch = mc_world::ReadScratch::new();
    let mut samples = 0;
    let keys = ["DataVersion", "blending_data"];
    for z in 0..32 {
        for x in -32..0 {
            let Some(bytes) = region.read_chunk(ChunkPos::new(x, z), &mut scratch).unwrap() else { continue };
            let (_, dom) = mc_nbt::read_named(bytes).unwrap();
            assert_eq!(
                mc_nbt::binary::read_named_fields(bytes, keys).unwrap(),
                keys.map(|key| dom.get(key).cloned()),
            );
            samples += 1;
            if samples == 16 {
                return;
            }
        }
    }
    panic!("wanted 16 saved vanilla chunks, found {samples}");
}