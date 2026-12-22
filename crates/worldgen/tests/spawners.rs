//! M5 worldgen check: a generated dungeon spawner carries the vanilla
//! block-entity NBT.
//!
//! `MonsterRoomFeature.place` (`MonsterRoomFeature`) places a
//! `minecraft:spawner` and then writes `SpawnData.entity.id` from `MOBS`
//! (`[skeleton, zombie, zombie, spider]`) through
//! `BaseSpawner.setEntityId` — the feature-side block-entity path
//! (`FeatureLevel::block_entity_nbt_mut`). Structure pieces (fortress blaze,
//! mineshaft cave spider, stronghold silverfish) write the same compound
//! shape through `structure::piece::set_spawner_entity_id`.

use std::collections::HashMap;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_random::RandomSource;
use mc_worldgen::chunk::ProtoChunkSections;
use mc_worldgen::climate::Sampler;
use mc_worldgen::feature::blocks::block_name;
use mc_worldgen::feature::region::{FeatureChunk, FeatureRegion, RegionChunks};
use mc_worldgen::feature::registry::{self, FeatureRegistry};
use mc_worldgen::feature::WorldgenContext;
use mc_worldgen::RandomState;

const MIN_Y: i32 = -64;
const HEIGHT: i32 = 384;

/// Flat stone world (floor/ceiling solid, like `features.rs`).
struct FlatChunks {
    chunks: HashMap<(i32, i32), FeatureChunk>,
}

impl FlatChunks {
    fn new(radius: i32) -> Self {
        let mut chunks = HashMap::new();
        for cz in -radius..=radius {
            for cx in -radius..=radius {
                let mut sections = ProtoChunkSections::new(MIN_Y, HEIGHT, cx, cz);
                let stone = mc_worldgen::feature::blocks::block("minecraft:stone");
                let dirt = mc_worldgen::feature::blocks::block("minecraft:dirt");
                let grass = mc_worldgen::feature::blocks::block("minecraft:grass_block");
                for x in 0..16 {
                    for z in 0..16 {
                        for y in MIN_Y..63 {
                            sections.set_surface_block(x, y, z, stone);
                        }
                        sections.set_surface_block(x, 63, z, dirt);
                        sections.set_surface_block(x, 64, z, grass);
                    }
                }
                chunks.insert((cx, cz), FeatureChunk::new(sections));
            }
        }
        Self { chunks }
    }

    fn set(&mut self, pos: BlockPos, state: BlockState) {
        let chunk = self
            .chunks
            .get_mut(&(pos.x >> 4, pos.z >> 4))
            .expect("chunk present");
        chunk.sections.set_surface_block(
            pos.x & 15,
            pos.y,
            pos.z & 15,
            state,
        );
    }
}

impl RegionChunks for FlatChunks {
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.chunks.contains_key(&(chunk_x, chunk_z))
    }
    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &FeatureChunk {
        self.chunks.get(&(chunk_x, chunk_z)).expect("chunk present")
    }
    fn chunk_mut(&mut self, chunk_x: i32, chunk_z: i32) -> &mut FeatureChunk {
        self.chunks
            .get_mut(&(chunk_x, chunk_z))
            .expect("chunk present")
    }
}

/// A flat-stone sampler for `minecraft:overworld` — built once per test and
/// borrowed through the placement calls.
struct WorldFix {
    sampler: Sampler,
}

impl WorldFix {
    fn new() -> Self {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        Self {
            sampler: Sampler::from_router(rs.router()),
        }
    }
}

fn gen_context() -> WorldgenContext {
    WorldgenContext {
        min_y: MIN_Y,
        gen_depth: HEIGHT,
        sea_level: 63,
        seed: 20260930,
        use_legacy_random: false,
        climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
    }
}

/// Place `minecraft:monster_room` at `origin` over a flat region with one
/// carved corridor through the room's ring (the vanilla hole condition wants
/// 1..=5 open ring cells; a single-z-plane corridor supplies exactly two).
fn place_dungeon(
    registry: &'static FeatureRegistry,
    fix: &WorldFix,
    origin: BlockPos,
    seed: i64,
) -> Option<FeatureChunk> {
    let worldgen = gen_context();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut chunks = FlatChunks::new(1);
    let air = mc_worldgen::feature::blocks::block("minecraft:air");
    for dx in -4..=4 {
        for y in origin.y..=origin.y + 3 {
            chunks.set(BlockPos::new(origin.x + dx, y, origin.z), air);
        }
    }
    let feature = registry
        .configured_by_id("minecraft:monster_room")
        .expect("minecraft:monster_room configured feature");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        &fix.sampler,
    );
    let mut random = RandomSource::create(seed as i64);
    if !feature.place_configured(&mut level, &worldgen, registry, &mut random, origin) {
        return None;
    }
    Some(level.into_source().chunk(0, 0).clone())
}

#[test]
fn generated_dungeon_spawner_writes_its_mob_id() {
    let registry = registry::registry();
    let fix = WorldFix::new();
    let origin = BlockPos::new(8, 58, 8);
    let mut placed = None;
    for seed in 0..64i64 {
        if let Some(chunk) = place_dungeon(registry, &fix, origin, seed) {
            placed = Some((seed, chunk));
            break;
        }
    }
    let (seed, chunk) = placed.expect("no seed produced a dungeon in 64 attempts");
    // The spawner block is there…
    assert_eq!(
        block_name(chunk.sections.get(8, 58, 8)),
        "minecraft:spawner",
        "seed {seed}: dungeon origin must carry the spawner"
    );
    // …with the vanilla block-entity compound: `{id: minecraft:mob_spawner,
    // x, y, z, SpawnData: {entity: {id: <mob>}}, SpawnPotentials: []}`
    // (`BaseSpawner.setEntityId` + `save`, `BaseSpawner`).
    let tag = chunk
        .block_entity(origin)
        .expect("dungeon spawner BE NBT written by the feature");
    assert_eq!(tag.get_str("id"), Some("minecraft:mob_spawner"));
    assert_eq!(tag.get_int("x"), Some(origin.x));
    assert_eq!(tag.get_int("y"), Some(origin.y));
    assert_eq!(tag.get_int("z"), Some(origin.z));
    let mob = tag
        .get_compound("SpawnData")
        .and_then(|sd| sd.get_compound("entity"))
        .and_then(|e| e.get_str("id"))
        .expect("SpawnData.entity.id");
    assert!(
        matches!(
            mob,
            "minecraft:skeleton" | "minecraft:zombie" | "minecraft:spider"
        ),
        "seed {seed}: dungeon mob must come from MonsterRoomFeature.MOBS, got {mob}"
    );
    assert_eq!(
        tag.get_list("SpawnPotentials").map(|l| l.len()),
        Some(0),
        "a fresh spawner carries an empty SpawnPotentials list"
    );
    eprintln!("seed {seed}: dungeon spawner mob {mob}");
}

#[test]
fn generated_fortress_spawner_writes_a_blaze_id() {
    // Nether fortress: `NetherFortressPieces` place `minecraft:spawner` and
    // write the blaze id through the structure-piece path
    // (`piece.rs::set_spawner_entity_id`, `NetherFortressPieces`).
    use mc_worldgen::chunkgen::{GenCache, GenDriver};
    use mc_worldgen::structure::check::create_structures_in;
    use mc_worldgen::structure::column::NoiseChunkGenerator;
    use mc_worldgen::structure::registry::global as structure_registry;
    use mc_worldgen::structure::HeightAccessor;

    let registry = structure_registry();
    let generator = NoiseChunkGenerator::from_preset("minecraft:nether");
    let seed = 20260930i64;
    let mut rs = RandomState::create("minecraft:nether", seed);
    let accessor = HeightAccessor::new(0, 256);
    let found = create_structures_in(registry, &generator, &mut rs, seed, (-64, -64, 63, 63), accessor);
    let fortress = found
        .starts
        .iter()
        .find(|row| row.structure_id == "minecraft:fortress")
        .expect("a nether fortress inside the search rectangle");
    let bb = fortress.bb;

    let cache = std::sync::Arc::new(GenCache::new(seed, false));
    let mut driver = GenDriver::new(cache, "nether", None, 0, 256);
    let mut hits: Vec<(mc_data::math::BlockPos, String)> = Vec::new();
    for cz in (bb.min_z >> 4)..=(bb.max_z >> 4) {
        for cx in (bb.min_x >> 4)..=(bb.max_x >> 4) {
            let out = driver
                .generate(mc_data::math::ChunkPos::new(cx, cz))
                .unwrap_or_else(|e| panic!("generate nether chunk [{cx},{cz}]: {e}"));
            for (pos, tag) in &out.chunk.block_entities {
                if tag.get_str("id") != Some("minecraft:mob_spawner") {
                    continue;
                }
                let id = tag
                    .get_compound("SpawnData")
                    .and_then(|sd| sd.get_compound("entity"))
                    .and_then(|e| e.get_str("id"))
                    .unwrap_or("<none>")
                    .to_string();
                hits.push((*pos, id));
            }
        }
    }
    assert!(
        !hits.is_empty(),
        "fortress chunk [{}, {}] carries no spawner block entity",
        fortress.chunk_pos.x,
        fortress.chunk_pos.z
    );
    for (pos, id) in &hits {
        assert_eq!(
            id, "minecraft:blaze",
            "fortress spawner at {pos:?} must carry the blaze id, got {id}"
        );
    }
    eprintln!(
        "fortress start [{},{}]: {} spawner(s)",
        fortress.chunk_pos.x,
        fortress.chunk_pos.z,
        hits.len()
    );
}

#[test]
fn dungeon_mob_id_is_one_of_the_vanilla_table() {
    // Sample many seeds: every successful placement must draw from MOBS
    // (`Util.getRandom` → `nextInt(4)`, zoo of skeleton/zombie/zombie/spider).
    let registry = registry::registry();
    let fix = WorldFix::new();
    let origin = BlockPos::new(8, 58, 8);
    let mut ids = std::collections::BTreeSet::new();
    for seed in 0..64i64 {
        if let Some(chunk) = place_dungeon(registry, &fix, origin, seed) {
            if let Some(mob) = chunk
                .block_entity(origin)
                .and_then(|t| t.get_compound("SpawnData"))
                .and_then(|sd| sd.get_compound("entity"))
                .and_then(|e| e.get_str("id"))
            {
                ids.insert(mob.to_string());
            }
        }
    }
    assert!(!ids.is_empty(), "no dungeon placed in 64 seeds");
    for id in &ids {
        assert!(
            matches!(
                id.as_str(),
                "minecraft:skeleton" | "minecraft:zombie" | "minecraft:spider"
            ),
            "unexpected dungeon mob {id}"
        );
    }
    eprintln!("64 seeds -> dungeon mobs: {ids:?}");
}
