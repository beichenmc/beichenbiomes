//! W9 live-generation engine tests: the `ChunkStatus` pyramid cache + driver
//! against the direct (non-engine) pipelines.
//!
//! The engine serves the live server; the acceptance is byte equality with
//! `mc-worldgen`'s direct generation and determinism at one thread. Both are
//! checked here on a small rect around the origin for the W9 fixture seed.

use std::collections::HashMap;
use std::sync::Arc;

use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::cache::{lock_footprint, DecoBounds, DecoOrder};
use mc_worldgen::chunkgen::{self, GenCache, GenDriver};
use mc_worldgen::feature::region::{FeatureChunk, RegionChunks};
use mc_worldgen::BiomeSource;

const SEED: i64 = 20260930;

/// `RegionChunks` over a map (the diff harness's shape).
#[derive(Default)]
struct MapChunks(HashMap<(i32, i32), FeatureChunk>);

impl RegionChunks for MapChunks {
    fn has_chunk(&self, x: i32, z: i32) -> bool {
        self.0.contains_key(&(x, z))
    }
    fn chunk(&self, x: i32, z: i32) -> &FeatureChunk {
        self.0.get(&(x, z)).unwrap_or_else(|| panic!("chunk [{x},{z}] missing"))
    }
    fn chunk_mut(&mut self, x: i32, z: i32) -> &mut FeatureChunk {
        self.0.get_mut(&(x, z)).unwrap_or_else(|| panic!("chunk [{x},{z}] missing"))
    }
}

/// Generate one chunk through the engine (fresh cache, single worker).
fn engine_chunk(pos: ChunkPos) -> (FeatureChunk, u16) {
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache, "overworld", None, -64, 384);
    let out = driver.generate(pos).expect("generate");
    (out.chunk, out.spawn_biome)
}

#[test]
fn engine_generates_a_full_chunk() {
    let pos = ChunkPos::new(0, 0);
    let (chunk, spawn_biome) = engine_chunk(pos);
    // Terrain exists: some solid block in the column (0, 0) above MIN_Y.
    let mut solid = 0;
    for y in -64..320 {
        if !chunk.sections.get(0, y, 0).is_air() {
            solid += 1;
        }
    }
    assert!(solid > 0, "no terrain generated");
    // A biome was resolved for the SPAWN step.
    let _ = spawn_biome;

    // The cache recorded a completed staircase for the chunk and its ring.
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    driver.generate(pos).expect("generate");
    let (status, shell, noise) = chunkgen::cached_status(&cache, pos).expect("status");
    assert_eq!(status, chunkgen::ENGINE_STATUS);
    assert!(shell, "structure shell published");
    // The noise chunk lived through SURFACE and CARVERS, the last steps that read it; FEATURES and later steps
    // never do, so it is dropped with the CARVERS completion (`driver.rs`, `run_step`).
    assert!(!noise, "noise chunk dropped once carvers completed");
    for dx in -8..=8 {
        for dz in -8..=8 {
            let p = ChunkPos::new(pos.x + dx, pos.z + dz);
            let (s, _, _) = chunkgen::cached_status(&cache, p).expect("ring status");
            assert!(
                s.at_least(mc_worldgen::chunkgen::ChunkStatus::StructureStarts),
                "ring {p:?} below structure_starts"
            );
        }
    }
    assert_eq!(driver.spawn_biome(pos), spawn_biome);
}

/// The engine is deterministic at one worker: two independent runs produce
/// identical chunk contents (blocks, biomes, heightmaps).
#[test]
fn engine_is_deterministic() {
    let pos = ChunkPos::new(0, 0);
    let (a, ba) = engine_chunk(pos);
    let (b, bb) = engine_chunk(pos);
    assert_eq!(ba, bb);
    for section in 0..a.sections.section_count() {
        assert_eq!(
            a.sections.section(section),
            b.sections.section(section),
            "blocks differ in section {section}"
        );
        assert_eq!(
            a.sections.biome_section(section),
            b.sections.biome_section(section),
            "biomes differ in section {section}"
        );
    }
    assert_eq!(a.sections.world_surface_wg, b.sections.world_surface_wg);
    assert_eq!(a.sections.ocean_floor_wg, b.sections.ocean_floor_wg);
}

/// Throughput probe (acceptance numbers): one worker, a small rect, print
/// per-chunk wall time. Not a pass/fail test.
#[test]
#[ignore = "timing probe: run with --release --ignored --nocapture"]
fn engine_timing_probe() {
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    let rect = 8;
    let start = std::time::Instant::now();
    let mut total = 0u64;
    for cz in 0..rect {
        for cx in 0..rect {
            let t = std::time::Instant::now();
            driver
                .generate(ChunkPos::new(cx, cz))
                .unwrap_or_else(|e| panic!("generate {cx},{cz}: {e}"));
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            total += 1;
            eprintln!("chunk {cx},{cz}: {ms:.1} ms");
        }
    }
    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "engine: {total} chunks in {secs:.2} s = {:.1} chunks/s (1 worker)",
        total as f64 / secs
    );
    for status in mc_worldgen::chunkgen::ChunkStatus::ALL {
        let ns = cache.stats.status_ns[status.index() as usize]
            .load(std::sync::atomic::Ordering::Relaxed);
        eprintln!("  {:>20}: {:>9.2} s", status.name(), ns as f64 / 1e9);
    }
}

/// Throughput probe (acceptance numbers): 4 workers on a shared cache, a
/// 32×32 rect split into 4 column stripes. Not a pass/fail test.
#[test]
#[ignore = "timing probe: run with --release --ignored --nocapture"]
fn engine_throughput_4_threads() {
    let cache = Arc::new(GenCache::new(SEED, false));
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        for t in 0..4 {
            let cache = cache.clone();
            scope.spawn(move || {
                let mut driver = GenDriver::new(cache, "overworld", None, -64, 384);
                for cz in 0..32 {
                    for cx in (t * 8)..(t * 8 + 8) {
                        driver
                            .generate(ChunkPos::new(cx, cz))
                            .unwrap_or_else(|e| panic!("generate {cx},{cz}: {e}"));
                    }
                }
            });
        }
    });
    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "4 workers: 1024 chunks in {secs:.2} s = {:.1} chunks/s",
        1024.0 / secs
    );
    eprintln!("cache entries: {}", chunkgen::cached_entries(&cache));
}

/// Cost probe for the STARTS step (the engine's dominant cost): placement
/// checks vs `Structure.generate` assembly attempts vs the
/// `getFirstOccupiedHeight` column scan. Not a pass/fail test.
#[test]
#[ignore = "timing probe: run with --release --ignored --nocapture"]
fn structure_starts_probe() {
    use mc_worldgen::structure::check::create_structure_starts;
    use mc_worldgen::structure::column::NoiseChunkGenerator;
    use mc_worldgen::structure::registry::global as registry_global;
    use mc_worldgen::structure::set::StructureState;
    use mc_worldgen::structure::world::{ChunkGeneratorAccess, HeightAccessor};

    let mut rs = mc_worldgen::RandomState::create("minecraft:overworld", SEED);
    let generator = NoiseChunkGenerator::from_preset("overworld");
    let registry = registry_global();
    let mut state = StructureState::create_for_normal(
        &registry.sets,
        &|id| registry.structure_biomes(id),
        &generator.biome_source,
        SEED,
    );
    let sampler = mc_worldgen::climate::Sampler::from_router(rs.router());
    let t = std::time::Instant::now();
    state.ensure_structures_generated(&generator.biome_source, &sampler);
    eprintln!("ensure_structures_generated: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);

    let accessor = HeightAccessor::new(-64, 384);
    let mut total_ns = 0u128;
    let mut claimed = 0u64;
    let mut chunks = 0u64;
    for cz in 0..16 {
        for cx in 0..16 {
            let mut starts = mc_worldgen::structure::GenStructureChunk::default();
            let t = std::time::Instant::now();
            let claimed_sets = create_structure_starts(
                registry,
                &mut state,
                &generator,
                &mut rs,
                &sampler,
                SEED,
                accessor,
                ChunkPos::new(cx, cz),
                &mut starts,
            );
            let ns = t.elapsed().as_nanos();
            total_ns += ns;
            chunks += 1;
            claimed += claimed_sets.len() as u64;
            if ns > 1_000_000 {
                eprintln!(
                    "  chunk ({cx},{cz}): {:.1} ms, claimed {:?}",
                    ns as f64 / 1e6,
                    claimed_sets
                        .iter()
                        .map(|(i, s)| (i, s.clone()))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    eprintln!(
        "create_structure_starts: {chunks} chunks, {claimed} claimed sets, {:.2} ms/chunk",
        total_ns as f64 / 1e3 / chunks as f64
    );

    let t = std::time::Instant::now();
    let n = 20;
    for i in 0..n {
        let x = 8 + i * 16;
        let y = generator.get_first_occupied_height(
            x,
            8,
            mc_worldgen::structure::HeightmapType::WorldSurfaceWg,
            &accessor,
            &mut rs,
        );
        let _ = y;
    }
    eprintln!(
        "get_first_occupied_height: {:.1} ms/call",
        t.elapsed().as_secs_f64() * 1e3 / n as f64
    );

    let t = std::time::Instant::now();
    let mut hits = 0u64;
    let sets = state.possible_structure_sets.len() as f64;
    for cz in 0..16 {
        for cx in 0..16 {
            for set_index in 0..state.possible_structure_sets.len() {
                if state.is_structure_chunk_at(
                    &generator.biome_source,
                    &sampler,
                    set_index,
                    cx,
                    cz,
                ) {
                    hits += 1;
                }
            }
        }
    }
    eprintln!(
        "placement checks: {:.1} us/check ({hits} hits)",
        t.elapsed().as_micros() as f64 / (256.0 * sets)
    );

    // Isolate the per-call pieces of `create_structure_starts`.
    let t = std::time::Instant::now();
    for _ in 0..256 {
        let s = mc_worldgen::climate::Sampler::from_router(rs.router());
        std::hint::black_box(&s);
    }
    eprintln!(
        "Sampler::from_router: {:.1} us/call",
        t.elapsed().as_micros() as f64 / 256.0
    );
    let t = std::time::Instant::now();
    for cz in 0..16 {
        for cx in 0..16 {
            let mut n = 0;
            for set_index in 0..state.possible_structure_sets.len() {
                if state.is_structure_chunk_at(
                    &generator.biome_source,
                    &sampler,
                    set_index,
                    cx,
                    cz,
                ) {
                    n += 1;
                }
            }
            std::hint::black_box(n);
        }
    }
    eprintln!(
        "placement loop: {:.1} ms/chunk",
        t.elapsed().as_secs_f64() * 1e3 / 256.0
    );
}

/// The engine's chunk equals the engine's own direct pipeline for the same
/// request order (the worldgen-side half of the acceptance: one worker, same
/// seeds, same jobs).
#[test]
fn engine_matches_direct_pipeline() {
    // Rect of four chunks, generated in the same order through both the
    // engine and `generate_to_carvers` + `decorate_rect` of the diff harness.
    let rect = [0, 0, 1, 1];
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache, "overworld", None, -64, 384);
    let mut engine: HashMap<(i32, i32), FeatureChunk> = HashMap::new();
    for cz in rect[1]..=rect[3] {
        for cx in rect[0]..=rect[2] {
            let out = driver
                .generate(ChunkPos::new(cx, cz))
                .unwrap_or_else(|e| panic!("generate {cx},{cz}: {e}"));
            engine.insert((cx, cz), out.chunk);
        }
    }

    // Direct reference: the diff harness's sweep (`decorate_rect`) over the
    // same rect plus its 2-chunk skirt.
    let mut rs = mc_worldgen::RandomState::create("minecraft:overworld", SEED);
    let rule_source = mc_worldgen::surface_rules::parse_rule_source_with(
        &mc_worldgen::WorldgenData::Vanilla,
        &rs.settings_json()["material_rule"],
    )
    .expect("embedded surface rules parse");
    let biome_source = BiomeSource::from_preset("overworld");
    let mut biome_cache = mc_worldgen::chunk::BiomePaletteCache::new();
    let mut map: HashMap<(i32, i32), FeatureChunk> = HashMap::new();
    for cz in rect[1] - 2..=rect[3] + 2 {
        for cx in rect[0] - 2..=rect[2] + 2 {
            let proto = mc_worldgen::generate_to_carvers(
                &mut rs,
                cx,
                cz,
                &biome_source,
                &mut biome_cache,
                mc_worldgen::carver::embedded_carver_table(),
                None,
                -64,
                384,
                &rule_source,
                None,
                None,
            );
            map.insert((cx, cz), FeatureChunk::new(proto));
        }
    }
    let worldgen = mc_worldgen::feature::WorldgenContext {
        min_y: -64,
        gen_depth: 384,
        sea_level: 63,
        seed: SEED,
        use_legacy_random: false,
        climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
    };
    let sampler = mc_worldgen::climate::Sampler::from_router(rs.router());
    {
        let mut chunks = MapChunks(std::mem::take(&mut map));
        // Decorate in the *engine's* claim order: job by job over the rect
        // (`cz`-outer/`cx`-inner, the request order), each job decorating the
        // 3×3 around it (`dz`-outer/`dx`-inner) and skipping centers already
        // decorated. Feature writes are last-writer-wins, so a different
        // order resolves border conflicts differently.
        let mut decorated: std::collections::HashSet<(i32, i32)> =
            std::collections::HashSet::new();
        for cz in rect[1]..=rect[3] {
            for cx in rect[0]..=rect[2] {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let center = (cx + dx, cz + dz);
                        if !decorated.insert(center) {
                            continue;
                        }
                        if let Err(err) = mc_worldgen::feature::decoration::apply_biome_decoration(
                            &mut chunks,
                            center,
                            "overworld",
                            worldgen.clone(),
                            &biome_source,
                            &sampler,
                            mc_worldgen::feature::registry::registry(),
                            None,
                        ) {
                            panic!("decoration {center:?}: {err}");
                        }
                    }
                }
            }
        }
        map = chunks.0;
    }

    let mut total = 0u64;
    let mut mismatched_chunks = 0u64;
    for cz in rect[1]..=rect[3] {
        for cx in rect[0]..=rect[2] {
            let got = &engine[&(cx, cz)];
            let exp = &map[&(cx, cz)];
            let mut diff = 0u64;
            for section in 0..got.sections.section_count() {
                for i in 0..4096usize {
                    if got.sections.section(section)[i] != exp.sections.section(section)[i] {
                        diff += 1;
                    }
                }
            }
            if diff > 0 {
                mismatched_chunks += 1;
                eprintln!("chunk {cx},{cz}: {diff} differing blocks");
            }
            total += diff;
        }
    }
    eprintln!("engine vs direct: {total} differing blocks in {mismatched_chunks} chunks");
    assert_eq!(total, 0, "engine output differs from the direct pipeline");
}

/// The proto chunk's array shape is the level's `LevelHeightAccessor`
/// (`new ProtoChunk(pos, UpgradeData.EMPTY, this.level, …)`,
/// `ChunkMap`), not the noise settings' band: the nether/end
/// level is 0..256 while their `noise_settings` fill only 0..128. A write
/// above y=127 (end-city pieces reach y=131) must therefore land, and the
/// noise fill must stay below 128 (`NoiseBasedChunkGenerator.fillFromNoise`
/// clamps the settings to the chunk, `NoiseBasedChunkGenerator`).
#[test]
fn level_height_accepts_nether_end_writes() {
    let mut proto = mc_worldgen::ProtoChunkSections::new_with_gen(0, 256, 0, 128, 0, 0);
    assert_eq!((proto.min_y, proto.height), (0, 256));
    assert_eq!((proto.gen_min_y, proto.gen_depth), (0, 128));
    assert!(proto.is_inside_build_height(200));
    assert!(!proto.is_inside_build_height(256));
    let stairs = mc_worldgen::feature::blocks::block("minecraft:purpur_stairs");
    proto.set_surface_block(3, 200, 4, stairs);
    assert_eq!(proto.get(3, 200, 4), stairs, "write above the noise band");

    // A real end chunk: the fill writes only the noise settings' band
    // (`NoiseSettings.clampToHeightAccessor`, `NoiseSettings`).
    let rs = mc_worldgen::RandomState::create("minecraft:end", SEED);
    let proto = mc_worldgen::fill_from_noise(
        &rs,
        0,
        0,
        &BiomeSource::from_preset("end"),
        0,
        256,
    );
    assert_eq!((proto.min_y, proto.height), (0, 256));
    assert_eq!((proto.gen_min_y, proto.gen_depth), (0, 128));
    for y in 128..256 {
        for z in 0..16i32 {
            for x in 0..16i32 {
                assert!(
                    proto.get(x as usize, y, z as usize).is_air(),
                    "noise fill wrote ({x},{y},{z}) above the settings band"
                );
            }
        }
    }
}

/// The end-city tower's `purpur_stairs` at y=131 (reference chunk (-215,183),
/// section 8; vanilla `dimension/minecraft/the_end` 0..256) must be generated.
/// The live generator writes pieces at their absolute y; the port used to
/// reject y>127 because the proto was sized by the noise settings (128).
#[test]
fn end_city_stair_above_127_is_generated() {
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache, "end", None, 0, 256);
    let out = driver.generate(ChunkPos::new(-215, 183)).expect("generate");
    // The reference's section 8 (y=128..143) holds purpur_stairs at local
    // (15, y=131, z=0..5) — the tower's stair column seen in the saved world.
    for z in 0..6usize {
        let state = out.chunk.sections.get(15, 131, z);
        assert_eq!(
            state.block().name(),
            "minecraft:purpur_stairs",
            "end-city stair at local (15,131,{z})"
        );
    }
}

// ---- Memory policy (compress, spill, retire): lossless and bounded -------------------------------------------

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use mc_data::math::BlockPos;
use mc_worldgen::chunkgen::cache::{
    MemoryPolicy, DECO_READ_RADIUS, MAINTAIN_BUDGET, MAINTAIN_PERIOD, PRODUCTION_COLD_EPOCHS,
};
use mc_worldgen::chunkgen::{GeneratedChunk, GenEntry};
use mc_worldgen::feature::blocks::HeightmapType;

fn test_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("worldgen-chunkgen-{}-{name}", std::process::id()))
}

/// The policy that exercises every mechanism as early as it can run: every packed core spills at once and every
/// finished core is retired at delivery. `disabled` keeps the cache exactly as it was before the mechanisms.
fn policy(spill: &Path, aggressive: bool) -> MemoryPolicy {
    if aggressive {
        MemoryPolicy {
            retire: true,
            compress: true,
            budget_bytes: 0,
            cold_after: 0,
            spill_dir: Some(spill.to_path_buf()),
            idle_after: None,
            idle_budget_bytes: 0,
        }
    } else {
        MemoryPolicy {
            retire: false,
            compress: false,
            budget_bytes: u64::MAX,
            cold_after: u64::MAX,
            spill_dir: None,
            idle_after: None,
            idle_budget_bytes: 0,
        }
    }
}

/// A digest of what a delivered chunk carries: blocks, biomes, heightmaps (primed flags included), block entities,
/// entities, pending ticks and post-processing marks.
fn digest(out: &GeneratedChunk) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let c = &out.chunk;
    out.spawn_biome.hash(&mut h);
    for i in 0..c.sections.section_count() {
        c.sections.section(i).hash(&mut h);
        c.sections.biome_section(i).hash(&mut h);
    }
    c.sections.world_surface_wg.hash(&mut h);
    c.sections.ocean_floor_wg.hash(&mut h);
    for map in [
        HeightmapType::OceanFloor,
        HeightmapType::WorldSurface,
        HeightmapType::MotionBlocking,
        HeightmapType::MotionBlockingNoLeaves,
    ] {
        c.heightmaps.primed_values(map).hash(&mut h);
    }
    let mut block_entities: Vec<(BlockPos, String)> = c
        .block_entities
        .iter()
        .map(|(p, nbt)| (*p, format!("{nbt:?}")))
        .collect();
    block_entities.sort();
    block_entities.hash(&mut h);
    format!("{:?}", c.entities).hash(&mut h);
    c.pending_leaf_ticks.hash(&mut h);
    c.pending_fluid_ticks.hash(&mut h);
    c.sections.post_processing.hash(&mut h);
    h.finish()
}

/// Generates `order` on one worker, digesting each delivered chunk. `maintain` runs the memory maintenance with the
/// given per-call packing budget after every delivery (`None`: never).
fn run_order(cache: &Arc<GenCache>, order: &[ChunkPos], maintain: Option<usize>) -> HashMap<ChunkPos, u64> {
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    let mut out = HashMap::new();
    for pos in order {
        let generated = driver
            .generate(*pos)
            .unwrap_or_else(|e| panic!("generate {pos:?}: {e}"));
        out.insert(*pos, digest(&generated));
        if let Some(max_pack) = maintain {
            cache.maintain(max_pack, None);
        }
    }
    out
}

/// Generation order that makes every mechanism matter: an 18×18 square (its centre entries have a complete
/// 17×17 neighbourhood, so they retire), a walk away to new terrain (cold cores get compressed and spilled), then a
/// strip back along the square's east edge, whose decorations read those cores again.
fn walk_away_and_back() -> Vec<ChunkPos> {
    let mut order = Vec::new();
    for z in 0..18 {
        for x in 0..18 {
            order.push(ChunkPos::new(x, z));
        }
    }
    for z in 0..4 {
        for x in 40..42 {
            order.push(ChunkPos::new(x, z));
        }
    }
    for z in 0..18 {
        for x in 18..21 {
            order.push(ChunkPos::new(x, z));
        }
    }
    order
}

/// Compressing, spilling and retiring change no delivered chunk: every chunk of the walk digests identically with
/// the mechanisms as aggressive as they can run and with them disabled.
#[test]
#[cfg_attr(debug_assertions, ignore = "heavy: run with --release")]
fn memory_policy_does_not_change_terrain() {
    let spill = test_dir("determinism");
    let order = walk_away_and_back();

    let disabled = Arc::new(GenCache::new(SEED, false));
    disabled.set_memory_policy(policy(&spill, false));
    let expected = run_order(&disabled, &order, None);
    assert_eq!(disabled.memory_report().retired, 0);

    let aggressive = Arc::new(GenCache::new(SEED, false));
    aggressive.set_memory_policy(policy(&spill, true));
    let got = run_order(&aggressive, &order, Some(usize::MAX));
    let report = aggressive.memory_report();
    eprintln!("aggressive run: {report:?}");
    assert!(report.retired > 0, "the square's centre entries must retire: {report:?}");
    assert!(report.spilled_cores > 0, "budget 0 spills every packed core: {report:?}");

    assert_eq!(got.len(), expected.len());
    for pos in &order {
        assert_eq!(got[pos], expected[pos], "delivered chunk {pos:?} differs with the memory policy on");
    }
    aggressive.close_spill();
    let _ = std::fs::remove_dir_all(&spill);
}

/// A straight walk through new terrain (a 17-wide strip, the least a delivered neighbourhood can be): the hot
/// proto count plateaus instead of growing with the walk, packed bytes stay within the budget, and only the
/// retired stubs grow. The walk is long enough for the biome palette memo to rotate, so its bound is exercised, and
/// the terrain it delivers is the terrain of the same walk with every memory mechanism off.
#[test]
#[cfg_attr(debug_assertions, ignore = "heavy: run with --release")]
fn live_memory_is_bounded_on_a_straight_walk() {
    const WALK: i32 = 64;
    const BUDGET: u64 = 1 << 20;
    /// Two generations of the 512-entry memos of `worldgen::chunk`: the most a memo holds.
    const MEMO_BOUND: u64 = 2 * 512;
    let spill = test_dir("bounded");
    let cache = Arc::new(GenCache::new(SEED, false));
    cache.set_memory_policy(MemoryPolicy {
        retire: true,
        compress: true,
        budget_bytes: BUDGET,
        cold_after: 3,
        spill_dir: Some(spill.clone()),
        idle_after: None,
        idle_budget_bytes: 0,
    });
    let walk: Vec<ChunkPos> = (0..WALK).flat_map(|x| (-8..=8).map(move |z| ChunkPos::new(x, z))).collect();
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    let mut samples = Vec::new();
    let mut digests: HashMap<ChunkPos, u64> = HashMap::new();
    for (i, pos) in walk.iter().enumerate() {
        let out = driver.generate(*pos).expect("generate");
        digests.insert(*pos, digest(&out));
        if (i + 1) % 17 == 0 {
            samples.push(cache.maintain(64, None));
        }
    }
    let half = (WALK / 2) as usize;
    let peak_first = samples[..half].iter().map(|s| s.hot_cores).max().unwrap_or(0);
    let peak_second = samples[half..].iter().map(|s| s.hot_cores).max().unwrap_or(0);
    let last = *samples.last().expect("samples");
    eprintln!(
        "walk of {WALK} columns: hot peak first half {peak_first}, second half {peak_second}; final {last:?}; \
         GenEntry {} bytes",
        std::mem::size_of::<GenEntry>()
    );
    // A linear leak would double the second half's peak; the plateau holds it within a ratio (the per-step
    // fluctuation is about one column).
    assert!(
        peak_second * 2 <= peak_first * 3,
        "hot cores grow with the walk: {peak_first} then {peak_second}"
    );
    assert!(last.retired > samples[half].retired, "retired stubs grow with the walk");
    assert!(last.packed_bytes <= BUDGET, "packed bytes {} exceed the budget", last.packed_bytes);
    // The memos are bounded, not one entry per chunk walked: a 1088-chunk walk would otherwise hold far more.
    assert!(
        samples.iter().all(|s| s.palette_entries <= MEMO_BOUND),
        "biome palette memo grows with the walk: {last:?}"
    );
    assert!(
        samples.iter().all(|s| s.structure_checks <= MEMO_BOUND),
        "structure-check memo grows with the walk: {last:?}"
    );
    eprintln!(
        "memos at the end of the walk: palettes {}, structure checks {}",
        last.palette_entries, last.structure_checks
    );
    // The same walk with every memory mechanism off delivers the same terrain.
    let disabled = Arc::new(GenCache::new(SEED, false));
    disabled.set_memory_policy(policy(&spill, false));
    let expected = run_order(&disabled, &walk, None);
    for pos in &walk {
        assert_eq!(digests[pos], expected[pos], "delivered chunk {pos:?} differs with the memory policy on");
    }
    cache.close_spill();
    let _ = std::fs::remove_dir_all(&spill);
}

/// `beichen-world`'s `gen-cache-maint` thread, as the test runs it: one maintenance round every `MAINTAIN_PERIOD` with
/// the production budget, until the returned sender is dropped.
fn spawn_production_maintenance(cache: Arc<GenCache>) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (stop, stop_rx) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::Builder::new()
        .name("gen-cache-maint".into())
        .spawn(move || loop {
            match stop_rx.recv_timeout(MAINTAIN_PERIOD) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    cache.maintain(usize::MAX, Some(MAINTAIN_BUDGET));
                }
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        })
        .expect("spawn gen-cache-maint");
    (stop, handle)
}

/// The straight walk of `live_memory_is_bounded_on_a_straight_walk`, under the production policy (the
/// `MemoryPolicy` defaults: `PRODUCTION_COLD_EPOCHS` cold window, 256 MiB budget) with the production maintenance
/// thread running alongside generation. Hot cores plateau at about one cold window of generation instead of growing
/// with the walk, packing keeps pace with generation, and every delivered chunk digests as with the mechanisms off.
#[test]
#[cfg_attr(debug_assertions, ignore = "heavy: run with --release")]
fn production_maintenance_keeps_hot_cores_bounded_on_a_long_walk() {
    // A column is 17 chunks (z in -8..=8). The first half must outlast one cold window (about 3 s of wall time) for
    // the plateau comparison to be meaningful: 100 columns is 1700 chunks, so a chunk may take up to ~1.7 ms.
    const WALK: i32 = 200;
    const WIDTH: u64 = 17;
    let order: Vec<ChunkPos> = (0..WALK).flat_map(|x| (-8..=8).map(move |z| ChunkPos::new(x, z))).collect();
    let spill = test_dir("production");

    let disabled = Arc::new(GenCache::new(SEED, false));
    disabled.set_memory_policy(policy(&spill, false));
    let expected = run_order(&disabled, &order, None);

    let cache = Arc::new(GenCache::new(SEED, false));
    cache.set_memory_policy(MemoryPolicy { spill_dir: Some(spill.clone()), ..MemoryPolicy::default() });
    let (stop, maint) = spawn_production_maintenance(cache.clone());
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    let mut got = HashMap::new();
    let mut samples = Vec::with_capacity(WALK as usize);
    let started = std::time::Instant::now();
    for x in 0..WALK {
        for z in -8..=8 {
            let pos = ChunkPos::new(x, z);
            let generated = driver.generate(pos).expect("generate");
            got.insert(pos, digest(&generated));
        }
        samples.push(cache.memory_report());
    }
    let elapsed = started.elapsed();
    drop(stop);
    maint.join().expect("gen-cache-maint thread");

    let half = samples.len() / 2;
    let peak_first = samples[..half].iter().map(|s| s.hot_cores).max().unwrap_or(0);
    let peak_second = samples[half..].iter().map(|s| s.hot_cores).max().unwrap_or(0);
    let max_packed = samples.iter().map(|s| s.packed_cores).max().unwrap_or(0);
    let last = *samples.last().expect("samples");

    // Hot cores are those touched within one cold window: the columns generated in it, plus the decoration reach of
    // DECO_READ_RADIUS columns on each side. The window is counted in columns at the measured pace, and the bound
    // takes twice that to cover rounds that run longer than their period.
    let window = MAINTAIN_PERIOD * PRODUCTION_COLD_EPOCHS as u32;
    let pace = elapsed / WALK as u32;
    let window_columns = (window.as_secs_f64() / pace.as_secs_f64()).ceil().max(1.0) as u64;
    let bound = WIDTH * (2 * window_columns + 2 * DECO_READ_RADIUS as u64);
    eprintln!(
        "production walk of {WALK} columns at {pace:?}/column: hot peak first half {peak_first}, second half \
         {peak_second}, bound {bound} ({window_columns} columns per cold window); final {last:?}"
    );
    assert!(
        window_columns <= half as u64,
        "the first half ({half} columns) does not outlast one cold window ({window_columns} columns): lengthen WALK"
    );
    // A rate-limited cap leaves the hot set growing with the walk; the plateau holds it within 1.2x.
    assert!(
        peak_second * 5 <= peak_first * 6,
        "hot cores grow with the walk under the production maintenance: {peak_first} then {peak_second}"
    );
    assert!(
        peak_second as u64 <= bound,
        "hot cores {peak_second} exceed the steady-state bound {bound} (one cold window of columns)"
    );
    assert!(max_packed > 0, "the maintenance thread never packed a core: {last:?}");
    assert!(last.retired > 0, "the strip's centre row must retire: {last:?}");

    assert_eq!(got.len(), expected.len());
    for pos in &order {
        assert_eq!(got[pos], expected[pos], "delivered chunk {pos:?} differs under the production maintenance");
    }
    cache.close_spill();
    let _ = std::fs::remove_dir_all(&spill);
}

/// A decoration pass's footprint is the 5×5 around its centre. Two passes exclude each other exactly when their
/// footprints share an entry: centres at most 4 chunks apart on both axes (Chebyshev distance ≤ 4). A write lost to
/// an overlap would need such a pair to run together, so this is the invariant the decoration lock now carries.
#[test]
fn footprints_overlap_exactly_within_four_chunks() {
    let cache = GenCache::new(SEED, false);
    let held = cache.footprint(ChunkPos::new(0, 0));
    let _held = lock_footprint(&held);
    for d in 1..=8 {
        for centre in [ChunkPos::new(d, 0), ChunkPos::new(0, -d), ChunkPos::new(d, d), ChunkPos::new(-d, d)] {
            let blocked = cache.footprint(centre).iter().any(|e| e.footprint.try_write().is_none());
            assert_eq!(blocked, d <= 4, "footprint of {centre:?} against the held footprint of (0, 0)");
        }
    }
}

/// Passes that lock overlapping footprints from several threads at once always make progress: every footprint is
/// taken in the one ascending order, so no two threads can each hold part of what the other needs.
#[test]
fn crossing_footprint_requests_do_not_deadlock() {
    let cache = Arc::new(GenCache::new(SEED, false));
    let a = ChunkPos::new(0, 0);
    let b = ChunkPos::new(3, -2);
    std::thread::scope(|s| {
        for centre in [a, b] {
            let cache = cache.clone();
            s.spawn(move || {
                for _ in 0..5_000 {
                    let footprint = cache.footprint(centre);
                    let _guards = lock_footprint(&footprint);
                }
            });
        }
    });
}

/// Decorating in parallel gives the terrain of one thread. `PhaseOrdered` is the reproducible reference: its passes
/// are fixed by phase, so the four threads below only change which disjoint passes overlap in time. A write that is
/// lost or applied out of order to a shared chunk changes that chunk's digest. Interleaved chunks make neighbouring
/// passes contend for footprints, and the reads of the passes must stay inside their footprints.
#[test]
#[cfg_attr(debug_assertions, ignore = "heavy: run with --release")]
fn parallel_decoration_matches_one_thread() {
    let bounds = DecoBounds { x0: -6, x1: 6, z0: -6, z1: 6 };
    let requested: Vec<ChunkPos> = (-5..=5).flat_map(|z| (-5..=5).map(move |x| ChunkPos::new(x, z))).collect();

    let serial = Arc::new(GenCache::new_with(SEED, false, DecoOrder::PhaseOrdered { bounds }));
    let expected = run_order(&serial, &requested, None);

    let threads = 4;
    let parallel = Arc::new(GenCache::new_with(SEED, false, DecoOrder::PhaseOrdered { bounds }));
    let mut got = HashMap::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let cache = parallel.clone();
                let order: Vec<ChunkPos> = requested.iter().copied().skip(t).step_by(threads).collect();
                s.spawn(move || run_order(&cache, &order, None))
            })
            .collect();
        for handle in handles {
            got.extend(handle.join().expect("generator thread"));
        }
    });
    assert_eq!(got.len(), expected.len());
    for pos in &requested {
        assert_eq!(got[pos], expected[pos], "delivered chunk {pos:?} differs with four threads");
    }
    let outside = parallel.stats.outer_reads_outside_footprint.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(outside, 0, "decoration reads beyond the footprint radius are not locked");
}

/// After an idle window with no generation requests, `maintain` flushes resident proto cores down to
/// `idle_budget_bytes` (spilling them losslessly to disk), and resuming generation across the perimeter
/// produces bit-identical chunks to a cache that never idle-flushed.
#[test]
fn idle_eviction_flushes_packed_cores_and_resumes_bit_identically() {
    let spill = test_dir("idle_flush");
    let _ = std::fs::remove_dir_all(&spill);

    let cache_idle = Arc::new(GenCache::new(SEED, false));
    cache_idle.set_memory_policy(MemoryPolicy {
        retire: true,
        compress: true,
        budget_bytes: 256 << 20,
        cold_after: 1,
        spill_dir: Some(spill.clone()),
        idle_after: Some(std::time::Duration::from_millis(600)),
        idle_budget_bytes: 0,
    });
    let cache_ref = Arc::new(GenCache::new(SEED, false));
    cache_ref.set_memory_policy(MemoryPolicy {
        retire: false,
        compress: false,
        budget_bytes: u64::MAX,
        cold_after: u64::MAX,
        spill_dir: None,
        idle_after: None,
        idle_budget_bytes: 0,
    });

    let mut d_idle = GenDriver::new(cache_idle.clone(), "overworld", None, -64, 384);
    let mut d_ref = GenDriver::new(cache_ref.clone(), "overworld", None, -64, 384);

    // Phase 1: generate a 4x4 patch.
    for x in 0..3 {
        for z in 0..3 {
            let pos = ChunkPos::new(x, z);
            let a = d_idle.generate(pos).expect("idle phase1");
            let b = d_ref.generate(pos).expect("ref phase1");
            assert_eq!(digest(&a), digest(&b), "phase 1 mismatch at {pos:?}");
        }
    }

    // While still active (< idle_after), budget is 256 MiB so packed cores stay resident (not spilled).
    cache_idle.note_activity();
    cache_idle.maintain(usize::MAX, None);
    cache_idle.note_activity();
    let active_rep = cache_idle.maintain(usize::MAX, None);
    assert!(active_rep.packed_cores > 0, "expected packed cores in memory before idle: {active_rep:?}");
    assert_eq!(active_rep.spilled_cores, 0, "should not spill below 256 MiB while active: {active_rep:?}");

    // Wait past idle_after and run maintenance: all resident cores must spill down to 0 bytes.
    std::thread::sleep(std::time::Duration::from_millis(700));
    let idle_rep = cache_idle.maintain(usize::MAX, None);
    assert_eq!(idle_rep.hot_cores, 0, "hot cores should drain on idle: {idle_rep:?}");
    assert_eq!(idle_rep.packed_cores, 0, "packed cores should spill on idle: {idle_rep:?}");
    assert_eq!(idle_rep.packed_bytes, 0, "packed bytes should hit 0 floor on idle: {idle_rep:?}");
    assert!(idle_rep.spilled_cores > 0, "spilled cores must preserve perimeter losslessly: {idle_rep:?}");

    // Phase 2: resume generation directly adjacent to the flushed perimeter.
    for x in 3..5 {
        for z in 0..3 {
            let pos = ChunkPos::new(x, z);
            let a = d_idle.generate(pos).expect("idle phase2");
            let b = d_ref.generate(pos).expect("ref phase2");
            assert_eq!(digest(&a), digest(&b), "post-idle resume mismatch at {pos:?}");
        }
    }

    cache_idle.close_spill();
    let _ = std::fs::remove_dir_all(&spill);
}
