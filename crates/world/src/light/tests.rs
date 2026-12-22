//! Light engine regression tests — small deterministic worlds through the
//! real propagator. Values follow from reading the vanilla algorithm
//! (`SkyLightEngine`/`BlockLightEngine`/`LightEngine`):
//!
//! - A torch emits 14; each step away costs `max(1, light_dampening)`
//!   (air costs 1). `propagateIncrease` only writes when `new > stored`.
//! - Open sky is seeded 15 from `ChunkSkyLightSources` down to the source
//!   bottom; removing the roof re-lights the whole column to 15.
//! - A solid block under open sky shadows the column below it (only the
//!   covered columns; neighbors stay 15 down to the floor).

use std::collections::HashMap;

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};

use crate::chunk::{Chunk, HeightRange};
use crate::light::engine::{LevelLightEngine, LightWorld};

/// Single-chunk world (2x2 when a test needs a neighbor chunk).
struct World {
    chunks: HashMap<(i32, i32), Chunk>,
}

impl World {
    fn single() -> Self {
        let mut w = Self { chunks: HashMap::new() };
        w.chunks
            .insert((0, 0), Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD));
        w
    }

    fn with_neighbor() -> Self {
        let mut w = Self::single();
        w.chunks
            .insert((1, 0), Chunk::new(ChunkPos { x: 1, z: 0 }, HeightRange::OVERWORLD));
        w
    }

    fn state(name: &str) -> BlockState {
        Block::from_name(name).unwrap().default_state()
    }

    /// Place without engine hooks (test setup), then refresh sources.
    fn put(&mut self, pos: BlockPos, state: BlockState) {
        let c = self.chunks.get_mut(&(pos.x >> 4, pos.z >> 4)).expect("test chunk");
        c.set_block(pos, state);
        c.invalidate_cache();
    }

    /// Lit like a server: heightmaps/sources, then init + runs to fixpoint.
    fn light(&mut self, engine: &mut LevelLightEngine) {
        for c in self.chunks.values_mut() {
            c.prime_heightmaps();
            let sources = crate::light::SkyLightSources::fill_from_new(c);
            c.sky_sources = sources;
        }
        // Multi-chunk: init center neighbors in a stable order so light can
        // cross borders; repeat init runs for coupled borders (cheap).
        let mut keys: Vec<(i32, i32)> = self.chunks.keys().copied().collect();
        keys.sort();
        for &(x, z) in &keys {
            engine.initialize_chunk(self, ChunkPos { x, z }, false);
        }
        for _ in 0..8 {
            if engine.run_updates(self) == 0 {
                break;
            }
        }
        for c in self.chunks.values_mut() {
            c.light_correct = true;
        }
    }

    /// Server-style incremental edit: set block, status, sources, check.
    fn edit(&mut self, engine: &mut LevelLightEngine, pos: BlockPos, state: BlockState) {
        let c = self.chunks.get_mut(&(pos.x >> 4, pos.z >> 4)).expect("test chunk");
        let idx = c.section_index(pos.y).unwrap();
        let was_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        let old = c.set_block(pos, state).unwrap_or(BlockState::AIR);
        let is_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        if was_empty != is_empty {
            engine.update_section_status(self, pos, is_empty);
        }
        engine.on_block_change(self, pos, old, state);
        for _ in 0..8 {
            if engine.run_updates(self) == 0 {
                break;
            }
        }
        let dirty = engine.take_dirty_light_sections();
        assert!(!dirty.is_empty(), "edit at {pos:?} produced no dirty light sections");
        for c in self.chunks.values_mut() {
            c.invalidate_cache();
        }
    }

    fn block_at(&self, engine: &LevelLightEngine, pos: BlockPos) -> i32 {
        engine.block_light_at(self, pos)
    }

    fn sky_at(&self, engine: &LevelLightEngine, pos: BlockPos) -> i32 {
        engine.sky_light_at(self, pos)
    }
}

impl LightWorld for World {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&(pos.x, pos.z))
    }
    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&(pos.x, pos.z))
    }
}

fn torch() -> BlockState {
    World::state("minecraft:torch")
}
fn stone() -> BlockState {
    World::state("minecraft:stone")
}

/// Enclosed 5x3x5 stone room (floor y=60, walls, roof y=63), torch at
/// (8,61,8). Air inside costs 1/step → 14,13,12,… — vanilla falloff.
/// The room must be fully dark from the sky: sky 0 at the torch.
#[test]
fn torch_falloff_in_enclosed_room() {
    let mut w = World::single();
    let s = stone();
    // Floor y=60: x,z in 6..=10.
    for x in 6..=10 {
        for z in 6..=10 {
            w.put(BlockPos { x, y: 60, z }, s);
        }
    }
    // Walls y=61..=62 ring + roof y=63 slab over x,z 6..=10.
    for y in 61..=62 {
        for x in 6..=10 {
            for z in 6..=10 {
                if x == 6 || x == 10 || z == 6 || z == 10 {
                    w.put(BlockPos { x, y, z }, s);
                }
            }
        }
    }
    for x in 6..=10 {
        for z in 6..=10 {
            w.put(BlockPos { x, y: 63, z }, s);
        }
    }
    w.put(BlockPos { x: 8, y: 61, z: 8 }, torch());

    let mut engine = LevelLightEngine::new(true, true);
    w.light(&mut engine);
    assert!(!engine.has_light_work());

    let at = |x, y, z| w.block_at(&engine, BlockPos { x, y, z });
    let sky = |x, y, z| w.sky_at(&engine, BlockPos { x, y, z });
    assert_eq!(at(8, 61, 8), 14);
    assert_eq!(at(9, 61, 8), 13);
    assert_eq!(at(10 - 1, 61, 8), 13);
    assert_eq!(at(9, 61, 9), 12);
    assert_eq!(at(8, 62, 8), 13);
    assert_eq!(at(7, 61, 7), 12);
    // Sky fully blocked inside the room.
    assert_eq!(sky(8, 61, 8), 0);
    assert_eq!(sky(8, 62, 8), 0);
    // …but open sky above the roof is 15.
    assert_eq!(sky(8, 64, 8), 15);
    // Block light doesn't leak through the stone walls.
    assert_eq!(at(5, 61, 8), 0);
    assert_eq!(at(8, 61, 5), 0);
}

/// Same room without the torch, roof placed then removed: removing the roof
/// restores sky 15 all the way down to the floor.
#[test]
fn roof_removal_restores_sky() {
    let mut w = World::single();
    let s = stone();
    for x in 6..=10 {
        for z in 6..=10 {
            w.put(BlockPos { x, y: 60, z }, s);
        }
    }
    for x in 6..=10 {
        for z in 6..=10 {
            w.put(BlockPos { x, y: 63, z }, s);
        }
    }
    // Walls y=61..=62 ring (open-sided roof would let sky flood
    // horizontally underneath — vanilla lights overhangs).
    for y in 61..=62 {
        for x in 6..=10 {
            for z in 6..=10 {
                if x == 6 || x == 10 || z == 6 || z == 10 {
                    w.put(BlockPos { x, y, z }, s);
                }
            }
        }
    }
    let mut engine = LevelLightEngine::new(true, true);
    w.light(&mut engine);

    // Roof on: the air at y=61 under the roof sees no sky.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y: 61, z: 8 }), 0);

    // Remove the whole roof through the incremental path.
    for x in 6..=10 {
        for z in 6..=10 {
            w.edit(&mut engine, BlockPos { x, y: 63, z }, BlockState::AIR);
        }
    }
    // Sky restored from the top of the world down to the floor.
    for y in [61, 62, 64, 100, 200, 319] {
        assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y, z: 8 }), 15, "y={y}");
    }
    // Layers exist exactly where vanilla keeps them: sections holding or
    // neighboring non-empty content (room spans sec_y 3..=4; far empty
    // sections store nothing — clients default absent sky to 15).
    let c = w.chunks.get(&(0, 0)).unwrap();
    assert!(c.light[8].sky.exists(), "sec_y 3 (room) has a layer");
    assert!(c.light[9].sky.exists(), "sec_y 4 (room roof row) has a layer");
}

/// Flat stone floor at y=60 plus a 5x5 stone roof at y=70 (x,z 6..=10):
/// the covered center column is shadowed while open columns read 15.
/// Algorithm-derived values: open edge column x=11 is a source (15 at
/// y=61); each horizontal air step costs 1, so x=10 → 14, x=9 → 13,
/// center x=8 → 12. The roof block itself stores 0; above it is 15.
#[test]
fn wide_roof_shadows_center_column() {
    let mut w = World::single();
    let s = stone();
    for x in 0..16 {
        for z in 0..16 {
            w.put(BlockPos { x, y: 60, z }, s);
        }
    }
    for x in 6..=10 {
        for z in 6..=10 {
            w.put(BlockPos { x, y: 70, z }, s);
        }
    }

    let mut engine = LevelLightEngine::new(true, true);
    w.light(&mut engine);

    // Above the roof: full sky.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y: 71, z: 8 }), 15);
    // Inside the roof block: 0.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y: 70, z: 8 }), 0);
    // Under-roof gradient from the open edge to the center.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 11, y: 61, z: 8 }), 15);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 10, y: 61, z: 8 }), 14);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 9, y: 61, z: 8 }), 13);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y: 61, z: 8 }), 12);
    // Same gradient higher up under the roof.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 8, y: 69, z: 8 }), 12);
    // Far open column unaffected.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 0, y: 61, z: 0 }), 15);
}

/// Torch light crosses a chunk border: torch at x=15 warms x=16 in the
/// neighbor chunk (14→13 across the face, 12 two out), proving the engine
/// propagates horizontally into loaded neighbors (vanilla floods neighbors
/// via stored layers — our shared `LightWorld` map likewise).
#[test]
fn torch_light_crosses_chunk_border() {
    let mut w = World::with_neighbor();
    let s = stone();
    // Floors in both chunks so sections exist.
    for x in 0..16 {
        for z in 0..16 {
            w.put(BlockPos { x, y: 60, z }, s);
            w.put(BlockPos { x: x + 16, y: 60, z }, s);
        }
    }
    // Roof both chunks to kill skylight interference at y=61.
    for x in 0..16 {
        for z in 0..16 {
            w.put(BlockPos { x, y: 64, z }, s);
            w.put(BlockPos { x: x + 16, y: 64, z }, s);
        }
    }
    w.put(BlockPos { x: 15, y: 61, z: 8 }, torch());

    let mut engine = LevelLightEngine::new(true, true);
    w.light(&mut engine);

    let at = |x, y, z| w.block_at(&engine, BlockPos { x, y, z });
    assert_eq!(at(15, 61, 8), 14);
    assert_eq!(at(16, 61, 8), 13);
    assert_eq!(at(17, 61, 8), 12);
    // Equal-distance diagonal in-chunk sanity: (15±1,61,8±1) are 12? No:
    // diagonals are 2 steps → 12, equal on both sides of the border.
    assert_eq!(at(14, 61, 8), 13);
    assert_eq!(at(14, 61, 9), 12);
    assert_eq!(at(16, 61, 9), 12);
}

/// Placing then breaking a stone block through the incremental path keeps
/// torch falloff exact: dig a hole for the torch in a wall-less floor first
/// under open sky… instead: torch in the open at night-equivalent (no sky
/// engine here), place a stone next to it (light drops behind the stone),
/// remove it (light returns). Uses block engine only so sky can't mask.
#[test]
fn incremental_place_and_remove_block() {
    let mut w = World::single();
    let s = stone();
    for x in 0..16 {
        for z in 0..16 {
            w.put(BlockPos { x, y: 60, z }, s);
        }
    }
    w.put(BlockPos { x: 8, y: 61, z: 8 }, torch());

    let mut engine = LevelLightEngine::new(true, false);
    w.light(&mut engine);
    let at = |w: &World, e: &LevelLightEngine, x, y, z| w.block_at(e, BlockPos { x, y, z });
    assert_eq!(at(&w, &engine, 10, 61, 8), 12);

    // Wall the torch off on +x: the direct face is occluded, but vanilla
    // floods around a 1-block pillar — the shortest open path is
    // 14→up/over-or-side: (10,61,8) drops to 10, not 0 (`shape_occludes`
    // only seals the shared face, LightEngine).
    w.edit(&mut engine, BlockPos { x: 9, y: 61, z: 8 }, s);
    assert_eq!(w.block_at(&engine, BlockPos { x: 8, y: 61, z: 8 }), 14);
    assert_eq!(w.block_at(&engine, BlockPos { x: 10, y: 61, z: 8 }), 10);

    // Remove it again: falloff returns exactly.
    w.edit(&mut engine, BlockPos { x: 9, y: 61, z: 8 }, BlockState::AIR);
    assert_eq!(at(&w, &engine, 10, 61, 8), 12);
    assert_eq!(at(&w, &engine, 11, 61, 8), 11);
}

/// Stored light survives an NBT round-trip and the engine trusts it:
/// a fully-lit chunk saved with `isLightOn` re-initializes from stored
/// layers without recomputation changing values.
#[test]
fn stored_light_roundtrip_is_kept() {
    let mut w = World::single();
    let s = stone();
    for x in 0..16 {
        for z in 0..16 {
            w.put(BlockPos { x, y: 60, z }, s);
        }
    }
    w.put(BlockPos { x: 8, y: 70, z: 8 }, s);

    let mut engine = LevelLightEngine::new(true, true);
    w.light(&mut engine);
    let before = w.sky_at(&engine, BlockPos { x: 4, y: 100, z: 4 });
    assert_eq!(before, 15);
    // Under the floating block the engine floods light in from the sides —
    // 15 minus the horizontal steps from the open column (vanilla
    // `SkyLightEngine.propagateIncrease`, NOT a hard 0: the old engine's
    // all-dark result was the stale-increase-queue bug).
    let under = w.sky_at(&engine, BlockPos { x: 8, y: 69, z: 8 });
    assert_eq!(under, 14);

    let tag = crate::nbt_conv::chunk_to_nbt(w.chunks.get(&(0, 0)).unwrap());
    let chunk2 =
        crate::nbt_conv::chunk_from_nbt(&tag, HeightRange::OVERWORLD)
            .unwrap()
            .expect("parses");
    assert!(chunk2.light_correct);
    assert!(chunk2.light[1..chunk2.range.light_sections()].iter().any(|l| l.sky.exists()));

    // Re-init from stored light: values identical, no sources re-seeded
    // (queued adoption, not recomputation).
    let mut w2 = World::single();
    w2.chunks.insert((0, 0), chunk2);
    let mut engine2 = LevelLightEngine::new(true, true);
    engine2.initialize_chunk(&mut w2, ChunkPos { x: 0, z: 0 }, true);
    engine2.run_updates(&mut w2);
    assert_eq!(w2.sky_at(&engine2, BlockPos { x: 4, y: 100, z: 4 }), 15);
    assert_eq!(w2.sky_at(&engine2, BlockPos { x: 8, y: 69, z: 8 }), under);
}

/// An all-air chunk with stored light (`isLightOn`) must not panic in
/// `setLightEnabled`: its sky-source map is the all-sentinel one, whose
/// `getHighestLowestSourceY` reads `NEGATIVE_INFINITY` (i32::MIN). Java's
/// `MIN - 1` wraps to `MAX` (SkyLightEngine), making the fill
/// loop empty; the Rust port subtracted in checked i32 and panicked in
/// debug builds ("attempt to subtract with overflow", engine.rs:1278).
/// The chunk arrives this way from a region save: any all-air chunk is
/// stamped `light_correct` on install, saved as `isLightOn`, and reloaded
/// with `initialize_chunk(_, true)`.
#[test]
fn all_air_chunk_with_stored_light_enables_without_overflow() {
    let mut w = World::single();
    let mut engine = LevelLightEngine::new(true, true);
    // All-sentinel map: every column reads NEG_INF.
    assert_eq!(
        w.chunks[&(0, 0)].sky_sources.highest_lowest_source_y(),
        crate::light::NEG_INF
    );
    engine.initialize_chunk(&mut w, ChunkPos { x: 0, z: 0 }, true);
    engine.run_updates(&mut w);
    // Vanilla fills nothing here (the wrapped `lowestFullySourceSectionY`
    // sits above every section), and absent sky rows read 15 — the column
    // is open sky from top to bottom.
    assert_eq!(w.sky_at(&engine, BlockPos { x: 4, y: 100, z: 4 }), 15);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 4, y: -60, z: 4 }), 15);

    // The same through the persistence shape that produced the crash:
    // install stamps `light_correct`, save writes `isLightOn`, load trusts
    // it (`initialize_chunk(_, true)` on the stored-light path).
    let c = w.chunks.get_mut(&(0, 0)).unwrap();
    c.light_correct = true;
    let tag = crate::nbt_conv::chunk_to_nbt(c);
    let loaded = crate::nbt_conv::chunk_from_nbt(&tag, HeightRange::OVERWORLD)
        .unwrap()
        .expect("parses");
    assert!(loaded.light_correct);
    assert_eq!(loaded.sky_sources.highest_lowest_source_y(), crate::light::NEG_INF);
    let mut w2 = World { chunks: HashMap::new() };
    w2.chunks.insert((0, 0), loaded);
    let mut engine2 = LevelLightEngine::new(true, true);
    engine2.initialize_chunk(&mut w2, ChunkPos { x: 0, z: 0 }, true);
    engine2.run_updates(&mut w2);
    assert_eq!(w2.sky_at(&engine2, BlockPos { x: 4, y: 100, z: 4 }), 15);
}

/// The gate-9 crash shape: a chunk whose only content is a fence (the
/// `join_spawn_stall` marked chunk) is NOT all-air (`has_only_air` counts
/// the fence), yet every column's sky source still runs below the world —
/// a fence neither dampens light (`getLightDampening` 0: not solid render,
/// `propagatesSkylightDown` true, BlockBehaviour) nor
/// occludes a full face (`isEdgeOccluded` false for air→fence, the post
/// shape is not a full block, ChunkSkyLightSources) — so the
/// map is all-sentinel and `getHighestLowestSourceY` reads
/// `NEGATIVE_INFINITY`. The column below the fence is open sky: 15.
///
/// `isLightOn` is only ever written after a lighting pass
/// (`lightChunk` → `setLightCorrect(true)`, ThreadedLevelLightEngine),
/// so a stored-light chunk always carries real `SkyLight` arrays. Light the
/// chunk fresh first, then drive the save/reload cycle that produced the
/// crash: with the all-sentinel map trusted (`initialize_chunk(_, true)`),
/// `setLightEnabled` read `NEG_INF - 1` and panicked before the sentinel
/// guard. The guard must skip the fill (vanilla's wrapped no-op,
/// SkyLightEngine) and the stored 15s survive.
#[test]
fn fence_only_chunk_with_stored_light_enables_without_overflow() {
    let mut w = World::single();
    w.put(BlockPos { x: 5, y: 70, z: 5 }, World::state("minecraft:oak_fence"));
    let c = w.chunks.get_mut(&(0, 0)).unwrap();
    c.sky_sources = crate::light::SkyLightSources::fill_from_new(c);
    assert_eq!(c.sky_sources.highest_lowest_source_y(), crate::light::NEG_INF);
    // Fresh lighting pass: the fence casts no sky shadow, so the whole
    // column — including below the fence — reads 15.
    let mut engine = LevelLightEngine::new(true, true);
    engine.initialize_chunk(&mut w, ChunkPos { x: 0, z: 0 }, false);
    engine.run_updates(&mut w);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 5, y: 69, z: 5 }), 15);
    assert_eq!(w.sky_at(&engine, BlockPos { x: 5, y: 71, z: 5 }), 15);

    // The persistence shape that produced the crash: stamp `light_correct`,
    // save writes `isLightOn`, load trusts it (`initialize_chunk(_, true)`).
    let c = w.chunks.get_mut(&(0, 0)).unwrap();
    c.light_correct = true;
    let tag = crate::nbt_conv::chunk_to_nbt(c);
    let loaded = crate::nbt_conv::chunk_from_nbt(&tag, HeightRange::OVERWORLD)
        .unwrap()
        .expect("parses");
    assert!(loaded.light_correct);
    assert_eq!(loaded.sky_sources.highest_lowest_source_y(), crate::light::NEG_INF);
    let mut w2 = World { chunks: HashMap::new() };
    w2.chunks.insert((0, 0), loaded);
    let mut engine2 = LevelLightEngine::new(true, true);
    engine2.initialize_chunk(&mut w2, ChunkPos { x: 0, z: 0 }, true);
    engine2.run_updates(&mut w2);
    assert_eq!(w2.sky_at(&engine2, BlockPos { x: 5, y: 69, z: 5 }), 15);
    assert_eq!(w2.sky_at(&engine2, BlockPos { x: 5, y: 71, z: 5 }), 15);
}

// ---------------------------------------------------------------------------
// Differential fuzz — pins the engine's exact observable output.
// ---------------------------------------------------------------------------

/// FNV-1a over 64-bit words.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn word(&mut self, w: u64) {
        for b in w.to_le_bytes() {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// xorshift64* — deterministic, dependency-free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Fold every stored light layer (variant + bytes) of every chunk, in key order.
fn hash_light(w: &World, h: &mut Fnv) {
    let mut keys: Vec<(i32, i32)> = w.chunks.keys().copied().collect();
    keys.sort();
    for k in keys {
        h.word(((k.0 as u32 as u64) << 32) | k.1 as u32 as u64);
        for sec in w.chunks[&k].light.iter() {
            for layer in [&sec.sky, &sec.block] {
                h.word(match layer {
                    crate::light::LightData::Absent => 0,
                    crate::light::LightData::Empty => 1,
                    crate::light::LightData::Filled(v) => 2 | (*v as u64) << 8,
                    crate::light::LightData::Data(_) | crate::light::LightData::DataZero => 3,
                });
                let mut buf = Vec::new();
                layer.write_bytes(&mut buf);
                if matches!(
                    layer,
                    crate::light::LightData::Data(_)
                        | crate::light::LightData::DataZero
                        | crate::light::LightData::Filled(_)
                ) {
                    h.bytes(&buf);
                }
            }
        }
    }
}

/// A seeded 3x3-chunk world (hills, caves, emitters, glass, slabs, stairs,
/// leaves), lit fresh, then hit with random edits and one chunk
/// unload/reload cycle. The hash covers the final light of every chunk **and**
/// everything the server drains from the engine after each batch
/// (`take_dirty_light_sections` in order, `take_light_changed_chunks`), so any
/// engine refactor must reproduce vanilla-port behaviour bit for bit: the
/// golden below was recorded from the pre-optimisation engine.
fn fuzz_world_hash(seed: u64) -> u64 {
    let mut rng = Rng(seed);
    let mut w = World { chunks: HashMap::new() };
    for cx in -1..=1 {
        for cz in -1..=1 {
            w.chunks.insert((cx, cz), Chunk::new(ChunkPos { x: cx, z: cz }, HeightRange::OVERWORLD));
        }
    }
    let stone = World::state("minecraft:stone");
    let palette: Vec<BlockState> = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:glass",
        "minecraft:torch",
        "minecraft:glowstone",
        "minecraft:oak_slab",
        "minecraft:oak_stairs",
        "minecraft:oak_leaves",
        "minecraft:lava",
        "minecraft:water",
        "minecraft:oak_fence",
    ]
    .iter()
    .map(|n| World::state(n))
    .collect();

    // Terrain: hilly stone surface, random caves below, scattered emitters.
    for x in -16i32..32 {
        for z in -16i32..32 {
            let top = 62 + ((x * 7 + z * 13).rem_euclid(9)) + rng.below(3) as i32;
            for y in 40..=top {
                let mut s = stone;
                if y < top - 1 && rng.below(100) < 22 {
                    s = BlockState::AIR;
                    if rng.below(100) < 6 {
                        s = World::state("minecraft:glowstone");
                    }
                }
                let c = w.chunks.get_mut(&(x >> 4, z >> 4)).unwrap();
                c.set_block(BlockPos { x, y, z }, s);
            }
        }
    }
    for c in w.chunks.values_mut() {
        c.invalidate_cache();
    }

    let mut engine = LevelLightEngine::new(true, true);
    let mut h = Fnv::new();
    w.light(&mut engine);
    hash_light(&w, &mut h);

    let drain = |engine: &mut LevelLightEngine, h: &mut Fnv| {
        for d in engine.take_dirty_light_sections() {
            h.word(d.node as u64);
            h.word(d.layer as u64);
        }
        for p in engine.take_light_changed_chunks() {
            h.word(((p.x as u32 as u64) << 32) | p.z as u32 as u64);
        }
    };
    drain(&mut engine, &mut h);

    // Same body as `World::edit`, minus the "must dirty something" assert.
    let edit = |w: &mut World, engine: &mut LevelLightEngine, pos: BlockPos, state: BlockState| {
        let Some(c) = w.chunks.get_mut(&(pos.x >> 4, pos.z >> 4)) else { return };
        let Some(idx) = c.section_index(pos.y) else { return };
        let was_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        let old = c.set_block(pos, state).unwrap_or(BlockState::AIR);
        let is_empty = c.sections[idx].as_ref().map_or(true, |s| s.has_only_air());
        if was_empty != is_empty {
            engine.update_section_status(w, pos, is_empty);
        }
        engine.on_block_change(w, pos, old, state);
    };

    let mut stash: Option<Chunk> = None;
    for step in 0..240u32 {
        // 1..6 edits per batch, then settle + drain like a server tick.
        for _ in 0..1 + rng.below(6) {
            let pos = BlockPos {
                x: rng.below(48) as i32 - 16,
                y: 42 + rng.below(40) as i32,
                z: rng.below(48) as i32 - 16,
            };
            let state = palette[rng.below(palette.len() as u64) as usize];
            edit(&mut w, &mut engine, pos, state);
        }
        for _ in 0..16 {
            if engine.run_updates(&mut w) == 0 {
                break;
            }
        }
        for c in w.chunks.values_mut() {
            c.invalidate_cache();
        }
        drain(&mut engine, &mut h);

        // Unload the (1,1) corner chunk at step 80 and bring it back at 160.
        if step == 80 {
            engine.unload_chunk(&mut w, ChunkPos { x: 1, z: 1 });
            stash = w.chunks.remove(&(1, 1));
            for _ in 0..16 {
                if engine.run_updates(&mut w) == 0 {
                    break;
                }
            }
            drain(&mut engine, &mut h);
        }
        if step == 160 {
            let c = stash.take().expect("stashed chunk");
            w.chunks.insert((1, 1), c);
            engine.initialize_chunk(&mut w, ChunkPos { x: 1, z: 1 }, false);
            for _ in 0..16 {
                if engine.run_updates(&mut w) == 0 {
                    break;
                }
            }
            drain(&mut engine, &mut h);
        }
        if step % 40 == 39 {
            hash_light(&w, &mut h);
        }
    }
    hash_light(&w, &mut h);
    h.0
}

/// Golden hashes recorded from the pre-optimisation engine (`nextwave56`).
#[test]
fn engine_output_is_bit_exact_under_random_edits() {
    const GOLDEN: [(u64, u64); 3] = [(0x1, 0x5c56_30b2_ffe8_6892), (0xC0FFEE, 0x8783_ac44_0ce3_91b1), (0x9E37_79B9_7F4A_7C15, 0x1d73_f241_7f86_fcc4)];
    let got: Vec<(u64, u64)> = GOLDEN.iter().map(|&(seed, _)| (seed, fuzz_world_hash(seed))).collect();
    for (seed, hash) in &got {
        eprintln!("fuzz seed {seed:#x} -> {hash:#018x}");
    }
    assert_eq!(got, GOLDEN, "light engine output changed");
}

#[test]
fn changed_light_sections_skip_unchanged_neighbors_and_capture_real_edits() {
    use crate::light::engine::{sec_x, sec_y, sec_z};
    use crate::light::{LightData, LightLayer};
    let stone = World::state("minecraft:stone");
    let glowstone = World::state("minecraft:glowstone");

    let make_stored_lit = |cx: i32, cz: i32, top_y: i32| {
        let mut c = Chunk::new(ChunkPos { x: cx, z: cz }, HeightRange::OVERWORLD);
        for x in 0..16 {
            for z in 0..16 {
                c.set_block(BlockPos { x: cx * 16 + x, y: top_y, z: cz * 16 + z }, stone);
            }
        }
        c.light_correct = true;
        for light in c.light.iter_mut() {
            light.sky = LightData::Filled(15);
            light.block = LightData::Empty;
        }
        c
    };

    // (a) Installing a stored light_correct=true chunk next to an already-lit neighbor
    // whose light layers do not change must emit 0 changed_sections (while affected is non-empty).
    let mut w = World { chunks: HashMap::new() };
    let mut engine = LevelLightEngine::new(true, true);
    w.chunks.insert((0, 0), make_stored_lit(0, 0, 64));
    engine.initialize_chunk(&mut w, ChunkPos { x: 0, z: 0 }, true);
    engine.run_updates(&mut w);
    let _ = engine.take_changed_light_sections();
    engine.clear_dirty_light_sections();
    let _ = engine.take_light_changed_chunks();

    w.chunks.insert((1, 0), make_stored_lit(1, 0, 64));
    engine.initialize_chunk(&mut w, ChunkPos { x: 1, z: 0 }, true);
    engine.run_updates(&mut w);
    assert!(
        !engine.take_dirty_light_sections().is_empty(),
        "affected still records initialize_section 3x3x3 fan-out for parity"
    );
    assert!(
        engine.take_changed_light_sections().is_empty(),
        "unchanged stored-lit install must emit 0 changed_sections"
    );

    // (b) Real border block-light edit emits exact changed sections in both chunks,
    // while an interior edit away from borders does NOT emit unchanged neighbor chunks.
    let redstone_torch = World::state("minecraft:redstone_torch");
    let interior = BlockPos { x: 8, y: 65, z: 8 };
    let c0 = w.chunks.get_mut(&(0, 0)).unwrap();
    let old = c0.set_block(interior, redstone_torch).unwrap();
    engine.on_block_change(&mut w, interior, old, redstone_torch);
    engine.run_updates(&mut w);
    let interior_changed = engine.take_changed_light_sections();
    assert!(
        interior_changed.iter().any(|d| d.layer == LightLayer::Block && sec_x(d.node) == 0 && sec_z(d.node) == 0 && sec_y(d.node) == 4),
        "interior redstone torch must mark its own block section changed"
    );
    assert!(
        interior_changed.iter().all(|d| sec_x(d.node) == 0 && sec_z(d.node) == 0),
        "interior redstone torch (emission 7) must not mark neighbor chunk (1,0) changed: {interior_changed:?}"
    );
    engine.clear_dirty_light_sections();

    let border = BlockPos { x: 15, y: 65, z: 8 };
    let c0 = w.chunks.get_mut(&(0, 0)).unwrap();
    let old = c0.set_block(border, glowstone).unwrap();
    engine.on_block_change(&mut w, border, old, glowstone);
    engine.run_updates(&mut w);
    let border_changed = engine.take_changed_light_sections();
    assert!(
        border_changed.iter().any(|d| d.layer == LightLayer::Block && sec_x(d.node) == 1 && sec_z(d.node) == 0 && sec_y(d.node) == 4),
        "border glowstone spilling across x=15|16 must mark neighbor chunk (1,0) section 4 changed"
    );
    engine.clear_dirty_light_sections();

    // (c) Absent -> Empty/Filled transition when a taller neighbor initializes an empty air section
    // above an existing chunk MUST still report that exact neighbor section as changed.
    let mut w2 = World { chunks: HashMap::new() };
    let mut e2 = LevelLightEngine::new(true, true);
    let mut low = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
    low.set_block(BlockPos { x: 2, y: 0, z: 2 }, stone);
    w2.chunks.insert((0, 0), low);
    e2.initialize_chunk(&mut w2, ChunkPos { x: 0, z: 0 }, false);
    e2.run_updates(&mut w2);
    let _ = e2.take_changed_light_sections();
    let _ = e2.take_light_changed_chunks();
    e2.clear_dirty_light_sections();

    let mut tall = Chunk::new(ChunkPos { x: 1, z: 0 }, HeightRange::OVERWORLD);
    tall.set_block(BlockPos { x: 18, y: 160, z: 2 }, stone);
    w2.chunks.insert((1, 0), tall);
    e2.initialize_chunk(&mut w2, ChunkPos { x: 1, z: 0 }, false);
    e2.run_updates(&mut w2);
    // Simulate run_light_init draining take_light_changed_chunks BEFORE tick_light:
    let _ = e2.take_light_changed_chunks();
    let tall_changed = e2.take_changed_light_sections();
    assert!(
        tall_changed.iter().any(|d| sec_x(d.node) == 0 && sec_z(d.node) == 0 && sec_y(d.node) == 10),
        "Absent->Empty/Filled section created in neighbor (0,0) must survive take_light_changed_chunks and emit"
    );
}

/// Vanilla reads neighbour `ChunkSkyLightSources` verbatim during
/// `propagateLightSources` / `getLowestSourceY`: a neighbour chunk that
/// has not run `initializeLightSources` yet contributes the all-sentinel
/// map, exactly like an absent chunk — its blocks must not be consulted
/// for sources. Fill-on-demand here shadowed border columns whenever a
/// chunk lighted before its neighbour reached `INITIALIZE_LIGHT`
/// (parity_light mismatches above ledges/canopies).
#[test]
fn uninitialized_neighbor_sources_read_as_absent() {
    let stone = World::state("minecraft:stone");
    let build = |with_neighbor: bool| {
        let mut w = World { chunks: HashMap::new() };
        let mut own = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        // Ground slab: every own column's sky source bottoms at y=61.
        for x in 0..16 {
            for z in 0..16 {
                own.set_block(BlockPos { x, y: 60, z }, stone);
            }
        }
        w.chunks.insert((0, 0), own);
        if with_neighbor {
            let mut n = Chunk::new(ChunkPos { x: 1, z: 0 }, HeightRange::OVERWORLD);
            // Ledge over the shared border column (world x=16): if its
            // sources were computed on demand, lowest=66 there would
            // change the owning chunk's border seeding/enqueues.
            for z in 0..16 {
                n.set_block(BlockPos { x: 16, y: 65, z }, stone);
            }
            w.chunks.insert((1, 0), n);
        }
        let mut engine = LevelLightEngine::new(true, true);
        engine.initialize_chunk(&mut w, ChunkPos { x: 0, z: 0 }, false);
        engine.run_updates(&mut w);
        (w, engine)
    };
    let (with_neighbor, engine_a) = build(true);
    let (without, engine_b) = build(false);
    // Open sky above the slab on the border column.
    assert_eq!(with_neighbor.sky_at(&engine_a, BlockPos { x: 15, y: 61, z: 8 }), 15);
    for y in 56..=72 {
        for x in 0..16 {
            for z in 0..16 {
                let pos = BlockPos { x, y, z };
                assert_eq!(
                    with_neighbor.sky_at(&engine_a, pos),
                    without.sky_at(&engine_b, pos),
                    "uninitialized neighbour must read as absent at {pos:?}"
                );
            }
        }
    }
}
