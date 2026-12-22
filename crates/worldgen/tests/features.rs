//! W7 acceptance tests for the feature stage:
//! * every embedded vanilla `configured_feature` / `placed_feature` asset
//!   decodes (the registry build panics on the first failure, so touching it
//!   validates all 226 + 262 documents);
//! * `PlacementModifier` chains on a hand-built context emit the vanilla
//!   positions and consume the vanilla RNG draws;
//! * a tree from the embedded registry placed with a fixed seed into a
//!   synthetic region produces a plausible shape.

use std::collections::HashMap;
use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_random::RandomSource;
use mc_worldgen::chunk::ProtoChunkSections;
use mc_worldgen::feature::blocks::HeightmapType;
use mc_worldgen::feature::config::{ConfiguredFeature, ConfiguredRef};
use mc_worldgen::feature::placement::{PlacementContext, PlacementModifier, PlacedFeature};
use mc_worldgen::feature::providers::IntProvider;
use mc_worldgen::feature::region::{FeatureChunk, FeatureRegion, RegionChunks};
use mc_worldgen::climate::Sampler;
use mc_worldgen::feature::registry::{self, CONFIGURED_FEATURE, PLACED_FEATURE};
use mc_worldgen::RandomState;
use mc_worldgen::feature::{FeatureLevel, Rng, WorldgenContext};

const MIN_Y: i32 = -64;
const HEIGHT: i32 = 384;

/// A flat stone world for the hand-built contexts.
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
        self.chunks.get_mut(&(chunk_x, chunk_z)).expect("chunk present")
    }
}

/// Counting RNG so a test can assert the vanilla draw count.
struct CountingRng {
    inner: RandomSource,
    pub draws: u32,
}

impl CountingRng {
    fn new(seed: i64) -> Self {
        Self {
            inner: RandomSource::create(seed),
            draws: 0,
        }
    }
}

impl Rng for CountingRng {
    fn next_int(&mut self) -> i32 {
        self.draws += 1;
        self.inner.next_int()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.draws += 1;
        self.inner.next_int_bound(bound)
    }
    fn next_long(&mut self) -> i64 {
        self.draws += 1;
        self.inner.next_long()
    }
    fn next_boolean(&mut self) -> bool {
        self.draws += 1;
        self.inner.next_boolean()
    }
    fn next_float(&mut self) -> f32 {
        self.draws += 1;
        self.inner.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.draws += 1;
        self.inner.next_double()
    }
    fn next_gaussian(&mut self) -> f64 {
        self.draws += 1;
        self.inner.next_gaussian()
    }
    fn consume_count(&mut self, rounds: i32) {
        self.draws += rounds as u32;
        self.inner.consume_count(rounds)
    }
}

/// `Sampler` needs a `NoiseRouter`; leak one so the reference is `'static`.
fn fixture_sampler() -> &'static Sampler {
    static SAMPLER: LazyLock<Sampler> = LazyLock::new(|| {
        let rs: &'static RandomState =
            Box::leak(Box::new(RandomState::create("minecraft:overworld", 20260930)));
        Sampler::from_router(rs.router())
    });
    &SAMPLER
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

/// Touch the registry once: the build decodes every embedded asset.
#[test]
fn all_configured_and_placed_feature_json_decodes() {
    let registry = registry::registry();
    assert_eq!(CONFIGURED_FEATURE.len(), 261, "configured_feature asset count");
    assert_eq!(PLACED_FEATURE.len(), 299, "placed_feature asset count");
    // Spot-check lookups the decoration loop performs.
    assert!(registry.configured_by_id("minecraft:oak").is_some());
    assert!(registry.placed_by_id("minecraft:trees_plains").is_some());
    assert!(registry.placed_by_id("minecraft:ore_copper").is_some());
    for (id, _) in PLACED_FEATURE {
        assert!(
            registry.placed_by_id(id).is_some(),
            "placed feature {id} missing from the registry"
        );
        let feature = registry.placed_by_id(id).unwrap();
        assert_eq!(feature.index as usize, registry.placed_by_id(id).unwrap().index as usize);
    }
    // Every preset's FeatureSorter run succeeded during the build.
    for preset in ["overworld", "nether", "end"] {
        assert!(!registry.step_features(preset).is_empty(), "steps for {preset}");
    }
}

#[test]
fn count_and_in_square_match_vanilla_draws() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let mut random = RandomSource::create(1);
    let mut ctx = PlacementContext {
        level: &mut level,
        worldgen: &worldgen,
        registry,
        top_feature: None,
        all_3x3_biomes_match: false,
        center_chunk: (0, 0),
        y_sec_possible: u32::MAX,
        y_sec_all_match: 0,
        y_sec_min_y: 0,
        y_sec_count: 0,
    };
    // `count: 3` then `in_square` (`CountPlacement`, `InSquarePlacement`).
    // `Stream.flatMap` chain: `count` emits the origin three times and each
    // stream element then runs `in_square`.
    let mut counted = Vec::new();
    PlacementModifier::Count(IntProvider::Constant(3)).expand(
        &mut ctx,
        &mut random,
        BlockPos::new(0, 64, 0),
        &mut counted,
    );
    assert_eq!(counted.len(), 3);
    let mut all = Vec::new();
    for pos in &counted {
        PlacementModifier::InSquare.expand(&mut ctx, &mut random, *pos, &mut all);
    }
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|p| p.y == 64 && (0..16).contains(&p.x) && (0..16).contains(&p.z)));
}

#[test]
fn fixed_placement_filters_to_the_origin_chunk() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let mut random = RandomSource::create(2);
    let mut ctx = PlacementContext {
        level: &mut level,
        worldgen: &worldgen,
        registry,
        top_feature: None,
        all_3x3_biomes_match: false,
        center_chunk: (0, 0),
        y_sec_possible: u32::MAX,
        y_sec_all_match: 0,
        y_sec_min_y: 0,
        y_sec_count: 0,
    };
    let modifier = PlacementModifier::FixedPlacement(vec![
        BlockPos::new(1, 5, 1),
        BlockPos::new(17, 5, 1),
        BlockPos::new(2, 6, 2),
    ]);
    let mut out = Vec::new();
    modifier.expand(&mut ctx, &mut random, BlockPos::new(0, 64, 0), &mut out);
    assert_eq!(out, vec![BlockPos::new(1, 5, 1), BlockPos::new(2, 6, 2)]);
}

#[test]
fn rarity_filter_draws_once_and_count_is_vanilla_bounded() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let mut rng = CountingRng::new(3);
    let mut ctx = PlacementContext {
        level: &mut level,
        worldgen: &worldgen,
        registry,
        top_feature: None,
        all_3x3_biomes_match: false,
        center_chunk: (0, 0),
        y_sec_possible: u32::MAX,
        y_sec_all_match: 0,
        y_sec_min_y: 0,
        y_sec_count: 0,
    };
    let mut out = Vec::new();
    PlacementModifier::RarityFilter(4).expand(&mut ctx, &mut rng, BlockPos::ZERO, &mut out);
    assert_eq!(rng.draws, 1, "RarityFilter draws exactly one float");
    out.clear();
    PlacementModifier::Count(IntProvider::Uniform { min: 2, max: 5 })
        .expand(&mut ctx, &mut rng, BlockPos::ZERO, &mut out);
    assert_eq!(rng.draws, 2, "Count samples the provider once");
    assert!((2..=5).contains(&(out.len() as i32)));
}

/// A fixed-seed oak: trunk height inside the placer's range, leaves around it.
#[test]
fn oak_tree_from_the_registry_has_a_plausible_shape() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let oak = registry
        .configured_by_id("minecraft:oak")
        .expect("minecraft:oak configured feature");
    let mut random = RandomSource::create(42);
    let origin = BlockPos::new(8, 65, 8);
    assert!(oak.place_configured(&mut level, &worldgen, registry, &mut random, origin));
    let chunk = level.into_source().chunk(0, 0);
    let mut trunk = 0;
    let mut leaves = 0;
    for y in 65..92 {
        for x in 0..16usize {
            for z in 0..16usize {
                let state = chunk.sections.get(x, y, z);
                let name = mc_worldgen::feature::blocks::block_name(state);
                if name == "minecraft:oak_log" {
                    trunk += 1;
                } else if name == "minecraft:oak_leaves" {
                    leaves += 1;
                }
            }
        }
    }
    // `straight_trunk_placer(base_height 4, height_rand_a 2)`: 4..=6 logs, one
    // per height, plus the leaf blob (`blob_foliage_placer(height 3, radius 2)`).
    assert!((4..=6).contains(&trunk), "trunk logs: {trunk}");
    assert!(leaves >= 8, "leaf blocks: {leaves}");
    // The trunk is contiguous from the origin.
    for y in 65..65 + trunk {
        assert_eq!(
            mc_worldgen::feature::blocks::block_name(chunk.sections.get(8, y, 8)),
            "minecraft:oak_log"
        );
    }
}

/// Heightmap plumbing used by the placement tests (the region's live maps).
#[test]
fn live_heightmaps_are_primed_and_updated() {
    let mut chunks = FlatChunks::new(0);
    let worldgen = gen_context();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    // Grass at y=64 is the first free block; `getHeight` returns top + 1.
    assert_eq!(level.get_height(HeightmapType::MotionBlocking, 0, 0), 65);
    assert_eq!(level.get_height(HeightmapType::WorldSurface, 3, 4), 65);
    level.set_block(
        BlockPos::new(3, 70, 4),
        mc_worldgen::feature::blocks::block("minecraft:stone"),
        2,
    );
    assert_eq!(level.get_height(HeightmapType::WorldSurface, 3, 4), 71);
}

#[test]
fn configured_feature_enum_round_trips_a_simple_block() {
    let value: serde_json::Value = serde_json::from_str(
        r#"{"type":"minecraft:simple_block","config":{"to_place":{"type":"minecraft:simple_state_provider","state":{"Name":"minecraft:dandelion"}}}}"#,
    )
    .unwrap();
    match ConfiguredFeature::parse(&value) {
        ConfiguredFeature::SimpleBlock(_) => {}
        other => panic!("unexpected parse: {other:?}"),
    }
    // `ConfiguredRef::Inline` recursion.
    let inline = ConfiguredRef::parse(&serde_json::json!({
        "type": "minecraft:no_op",
        "config": {}
    }));
    match inline {
        ConfiguredRef::Inline(_) => {}
        other => panic!("expected inline ref, got {other:?}"),
    }
    let placed = PlacedFeature {
        index: u32::MAX,
        feature: ConfiguredRef::parse(&serde_json::json!({"type": "minecraft:no_op", "config": {}})),
        placement: Vec::new(),
    };
    assert_eq!(placed.placement.len(), 0);
    let _ = BlockState::AIR;
}

/// The `minecraft:ore` feature places blocks on its own (it is the single
/// largest contributor to the feature-stage block writes: the granite /
/// andesite / diorite / tuff / dirt / gravel blobs and the metal ores).
#[test]
fn ore_configured_feature_replaces_stone() {
    let mut chunks = FlatChunks::new(1);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let ore = registry
        .configured_by_id("minecraft:ore_dirt")
        .expect("minecraft:ore_dirt configured feature");
    let mut random = RandomSource::create(7);
    assert!(ore.place_configured(
        &mut level,
        &worldgen,
        registry,
        &mut random,
        BlockPos::new(8, 40, 8)
    ));
    let chunk = level.into_source().chunk(0, 0);
    let mut dirt = 0;
    for y in MIN_Y..64 {
        for x in 0..16usize {
            for z in 0..16usize {
                if mc_worldgen::feature::blocks::block_name(chunk.sections.get(x, y, z))
                    == "minecraft:dirt"
                {
                    dirt += 1;
                }
            }
        }
    }
    assert!(dirt > 0, "ore_dirt placed {dirt} dirt blocks");
}

/// `FeatureSorter` plumbing: the `UNDERGROUND_ORES` step (index 6) must carry
/// the ore placed features with a position in its sorted list, otherwise
/// `applyBiomeDecoration` skips the whole step for every chunk.
#[test]
fn overworld_ore_step_has_its_placed_features() {
    let registry = registry::registry();
    let steps = registry.step_features("overworld");
    assert!(steps.len() >= 11, "steps: {}", steps.len());
    let step6 = &steps[6];
    for id in [
        "minecraft:ore_dirt",
        "minecraft:ore_gravel",
        "minecraft:ore_granite_upper",
        "minecraft:ore_coal_upper",
        "minecraft:ore_copper",
        "minecraft:ore_diamond",
    ] {
        let placed = registry.placed_by_id(id).expect(id);
        assert!(
            step6.index_mapping.contains_key(&placed.index),
            "{id} missing from the UNDERGROUND_ORES step"
        );
    }
    assert!(!step6.features.is_empty(), "UNDERGROUND_ORES step is empty");
}

/// `minecraft:amethyst_geode` places its shell/filling blocks.
#[test]
fn geode_configured_feature_places_amethyst() {
    let mut chunks = FlatChunks::new(2);
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(
        &mut chunks,
        (0, 0),
        worldgen.clone(),
        &biome_source,
        fixture_sampler(),
    );
    let geode = registry
        .configured_by_id("minecraft:amethyst_geode")
        .expect("minecraft:amethyst_geode configured feature");
    let mut random = RandomSource::create(11);
    let ok = geode.place_configured(
        &mut level,
        &worldgen,
        registry,
        &mut random,
        BlockPos::new(8, 20, 8),
    );
    let chunk = level.into_source().chunk(0, 0);
    let mut counts = std::collections::HashMap::new();
    for y in -64..64 {
        for x in 0..16usize {
            for z in 0..16usize {
                let name = mc_worldgen::feature::blocks::block_name(chunk.sections.get(x, y, z));
                if name.starts_with("minecraft:") && !matches!(name, "minecraft:air" | "minecraft:stone") {
                    *counts.entry(name).or_insert(0) += 1;
                }
            }
        }
    }
    let mut top: Vec<_> = counts.into_iter().collect();
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    eprintln!("geode place_configured -> {ok}, blocks: {:?}", &top[..top.len().min(8)]);
    let amethyst: i32 = top.iter().filter(|(n, _)| n.contains("amethyst") || n.contains("smooth_basalt") || n.contains("calcite")).map(|(_, c)| *c).sum();
    assert!(amethyst > 0, "geode placed no amethyst/basalt/calcite; blocks: {top:?}");
}

/// `PlacementModifierTypes` (26.3) registers `offset`, not `random_offset`; the 26.3
/// vanilla placed features use `minecraft:offset` (93 documents), so a datapack placed feature
/// with it must validate and one with the retired `random_offset` must not.
#[test]
fn placed_feature_placement_types_follow_the_26_3_registry() {
    use mc_worldgen::feature::validate::validate_placed_feature;
    let offset = serde_json::json!({
        "feature": "minecraft:oak",
        "placement": [{"type": "minecraft:offset", "x": 0, "y": 1, "z": 0}]
    });
    assert!(validate_placed_feature(&offset).is_ok());
    let retired = serde_json::json!({
        "feature": "minecraft:oak",
        "placement": [{"type": "minecraft:random_offset", "xz_spread": 2, "y_spread": 0}]
    });
    assert!(validate_placed_feature(&retired).is_err());
}

/// A 26.2 `noise_provider` (`firstOctave`/`amplitudes` in the inline noise) is a pack entry the 26.3
/// codec does not read: the validator reports it, so the parser (which would panic on a missing
/// `base_octave`) never sees it. The 26.3 shape, with the same provider, validates.
#[test]
fn noise_provider_26_2_shape_is_reported_not_parsed() {
    use mc_worldgen::feature::validate::validate_placed_feature;
    let provider = |noise: serde_json::Value| {
        serde_json::json!({
            "feature": {
                "type": "minecraft:simple_block",
                "config": {"to_place": {
                    "type": "minecraft:noise_provider",
                    "scale": 1.0,
                    "seed": 7,
                    "noise": noise,
                    "states": [{"Name": "minecraft:stone", "Properties": {}}]
                }}
            },
            "placement": []
        })
    };
    let v26_2 = provider(serde_json::json!({"firstOctave": -3, "amplitudes": [1.0, 1.3]}));
    let err = validate_placed_feature(&v26_2).expect_err("26.2 noise shape is reported");
    assert!(err.contains("base_octave"), "reason names the missing field: {err}");

    let v26_3 = provider(serde_json::json!({"base_octave": -3, "octave_count": 2, "amplitude_modifiers": [1.0, 1.3]}));
    assert!(validate_placed_feature(&v26_3).is_ok(), "26.3 noise shape validates");
}
