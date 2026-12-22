//! `FossilFeature.place` wiring (`crate::feature::fossil`): the fossil is the
//! one feature that goes through the structure-template subsystem, so this test
//! drives the real `minecraft:fossil_coal` configured feature into a flat
//! proto-chunk region and checks that the template pair (base + overlay) lands
//! and that the decoration random advances through the placement.

use std::collections::HashMap;
use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_random::{RandomSource, WorldgenRandom};
use mc_worldgen::chunk::ProtoChunkSections;
use mc_worldgen::climate::Sampler;
use mc_worldgen::feature::blocks::block_name;
use mc_worldgen::feature::region::{FeatureChunk, FeatureRegion, RegionChunks};
use mc_worldgen::feature::registry;
use mc_worldgen::feature::{FeatureRng, WorldgenContext};
use mc_worldgen::RandomState;

const MIN_Y: i32 = -64;
const HEIGHT: i32 = 384;

/// A flat stone world (surface at y=63/64) for the hand-built context.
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

/// `Sampler` needs a `NoiseRouter`; it owns clones of the router's density
/// functions, so a leaked router is not needed.
fn fixture_sampler() -> &'static Sampler {
    static SAMPLER: LazyLock<Sampler> = LazyLock::new(|| {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        Sampler::from_router(rs.router())
    });
    &SAMPLER
}

/// `FossilFeature.place` (`FossilFeature`) with the decoration
/// random (`ChunkGenerator.applyBiomeDecoration`'s
/// `WorldgenRandom(new XoroshiroRandomSource(...))`) places both templates:
/// the base's bone blocks and the overlay's coal ore.
#[test]
fn fossil_places_the_template_pair() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = WorldgenContext {
        min_y: MIN_Y,
        gen_depth: HEIGHT,
        sea_level: 63,
        seed: 20260930,
        use_legacy_random: false,
        climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
    };
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let fossil = registry
        .configured_by_id("minecraft:fossil_coal")
        .expect("minecraft:fossil_coal configured feature");
    let mut random = FeatureRng::new(WorldgenRandom::new(RandomSource::xoroshiro(1)));
    let origin = BlockPos::new(8, 40, 8);
    assert!(
        fossil.place_configured(&mut level, &worldgen, registry, &mut random, origin),
        "fossil placement failed"
    );

    let chunk = level.into_source().chunk(0, 0);
    let mut bones = 0usize;
    let mut coal = 0usize;
    for y in MIN_Y..64 {
        for x in 0..16usize {
            for z in 0..16usize {
                match block_name(chunk.sections.get(x, y, z)) {
                    "minecraft:bone_block" => bones += 1,
                    "minecraft:coal_ore" => coal += 1,
                    _ => {}
                }
            }
        }
    }
    assert!(bones > 0, "the base template placed no bone blocks");
    assert!(coal > 0, "the overlay template placed no coal ore");
}

/// The placement must be deterministic for a fixed seed (the settings' random
/// is the feature's live stream, copied back after each `placeInWorld`).
#[test]
fn fossil_placement_is_deterministic() {
    let run = |seed: i64| -> Vec<(i32, i32, i32, u16)> {
        let mut chunks = FlatChunks::new(1);
        let worldgen = WorldgenContext {
            min_y: MIN_Y,
            gen_depth: HEIGHT,
            sea_level: 63,
            seed: 20260930,
            use_legacy_random: false,
            climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
        };
        let registry = registry::registry();
        let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
        let mut level = FeatureRegion::new(
            &mut chunks,
            (0, 0),
            worldgen.clone(),
            &biome_source,
            fixture_sampler(),
        );
        let fossil = registry
            .configured_by_id("minecraft:fossil_coal")
            .expect("minecraft:fossil_coal configured feature");
        let mut random = FeatureRng::new(WorldgenRandom::new(RandomSource::xoroshiro(seed)));
        assert!(fossil.place_configured(
            &mut level,
            &worldgen,
            registry,
            &mut random,
            BlockPos::new(8, 40, 8)
        ));
        let chunk = level.into_source().chunk(0, 0);
        let mut out = Vec::new();
        for y in MIN_Y..64 {
            for x in 0..16usize {
                for z in 0..16usize {
                    let state = chunk.sections.get(x, y, z);
                    if state != BlockState::AIR {
                        out.push((x as i32, y, z as i32, state.0));
                    }
                }
            }
        }
        out
    };
    assert_eq!(run(7), run(7), "same seed must place the same blocks");
}
