//! Regression tests for Minecraft 26.4 worldgen schema and behavior changes:
//!
//! 1. `noise_settings` removed `default_block` in 26.4 and moved the terrain
//!    fallback block (`stone`, `netherrack`, `end_stone`) to the terminal
//!    `minecraft:block` entry of `material_rule` (with unmatched solid cells
//!    clearing to air).
//! 2. Overworld, Nether, and End generate real solid terrain (not air/water/lava only).
//! 3. All 7 vanilla 26.4 `noise_settings` resolve non-AIR terrain defaults.
//! 4. 26.4 feature additions/updates: `minecraft:large_speleothem` (`base_block`),
//!    `minecraft:speleothem_cluster` (`placement_options`: `ceiling_only`,
//!    `allow_water_placement`, `set_attached`), `minecraft:crevasse` (`ice_crevasse`),
//!    `minecraft:matching_fluids` (`state: {source: "true"}`), and 26.4
//!    `minecraft:spring_feature` (`minecraft:water`/`lava` with `source`).

use std::collections::HashMap;
use std::sync::Arc;

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::RandomSource;
use mc_worldgen::chunk::{BiomePaletteCache, NoiseGeneratorSettings, ProtoChunkSections};
use mc_worldgen::chunkgen::{GenCache, GenDriver};
use mc_worldgen::climate::Sampler;
use mc_worldgen::feature::blocks::{self, FluidState, HeightmapType};
use mc_worldgen::feature::config::ConfiguredFeature;
use mc_worldgen::feature::predicates::BlockPredicate;
use mc_worldgen::feature::region::{FeatureChunk, FeatureRegion, RegionChunks};
use mc_worldgen::feature::registry;
use mc_worldgen::feature::validate::validate_configured_feature;
use mc_worldgen::feature::{FeatureLevel, WorldgenContext};
use mc_worldgen::surface_rules::parse_rule_source_with;
use mc_worldgen::surface_system::SurfaceSystem;
use mc_worldgen::{BiomeSource, RandomState, WorldgenData};

struct MapChunks {
    chunks: HashMap<(i32, i32), FeatureChunk>,
}

impl MapChunks {
    fn filled(radius: i32, min_y: i32, height: i32, fill: impl Fn(i32, i32, i32) -> BlockState) -> Self {
        let mut chunks = HashMap::new();
        for cz in -radius..=radius {
            for cx in -radius..=radius {
                let mut sections = ProtoChunkSections::new(min_y, height, cx, cz);
                for x in 0..16i32 {
                    for z in 0..16i32 {
                        let wx = cx * 16 + x;
                        let wz = cz * 16 + z;
                        for y in min_y..min_y + height {
                            let st = fill(wx, y, wz);
                            if !st.is_air() {
                                sections.set_surface_block(x, y, z, st);
                            }
                        }
                    }
                }
                chunks.insert((cx, cz), FeatureChunk::new(sections));
            }
        }
        Self { chunks }
    }
}

impl RegionChunks for MapChunks {
    fn has_chunk(&self, cx: i32, cz: i32) -> bool {
        self.chunks.contains_key(&(cx, cz))
    }
    fn chunk(&self, cx: i32, cz: i32) -> &FeatureChunk {
        self.chunks.get(&(cx, cz)).expect("chunk present")
    }
    fn chunk_mut(&mut self, cx: i32, cz: i32) -> &mut FeatureChunk {
        self.chunks.get_mut(&(cx, cz)).expect("chunk present")
    }
}

fn count_blocks_in_chunk(sections: &ProtoChunkSections) -> HashMap<&'static str, usize> {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    let max_y = sections.min_y + sections.height;
    for y in sections.min_y..max_y {
        for x in 0..16usize {
            for z in 0..16usize {
                let st = sections.get(x, y, z);
                *counts.entry(st.block().name()).or_insert(0) += 1;
            }
        }
    }
    counts
}

#[test]
fn all_vanilla_26_4_noise_settings_resolve_solid_default_block() {
    let data = WorldgenData::vanilla();
    let expected = [
        ("minecraft:overworld", "minecraft:stone"),
        ("minecraft:amplified", "minecraft:stone"),
        ("minecraft:large_biomes", "minecraft:stone"),
        ("minecraft:caves", "minecraft:stone"),
        ("minecraft:floating_islands", "minecraft:stone"),
        ("minecraft:nether", "minecraft:netherrack"),
        ("minecraft:end", "minecraft:end_stone"),
    ];
    for (id, want_block) in expected {
        let raw = data
            .noise_settings_json(id)
            .unwrap_or_else(|| panic!("missing noise_settings {id}"));
        let v: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        let settings = NoiseGeneratorSettings::from_json_with_data(&v, &data);
        assert_eq!(
            settings.default_block.block().name(),
            want_block,
            "noise_settings {id} resolved unexpected default_block"
        );
        assert!(
            settings.clear_unmatched_to_air,
            "26.4 noise_settings {id} omits default_block and must enable clear_unmatched_to_air"
        );
    }
}

#[test]
fn overworld_nether_end_generate_real_solid_terrain() {
    const SEED: i64 = 23559644;

    // 1. Overworld: bedrock + deepslate + stone + surface/ores (not air+water+lava only!)
    let ow_cache = Arc::new(GenCache::new(SEED, false));
    let mut ow_driver = GenDriver::new(ow_cache, "overworld", None, -64, 384);
    let ow = ow_driver.generate(ChunkPos::new(0, 0)).expect("overworld chunk");
    let ow_counts = count_blocks_in_chunk(&ow.chunk.sections);
    let stone = *ow_counts.get("minecraft:stone").unwrap_or(&0);
    let deepslate = *ow_counts.get("minecraft:deepslate").unwrap_or(&0);
    let bedrock = *ow_counts.get("minecraft:bedrock").unwrap_or(&0);
    assert!(
        stone > 2000 && deepslate > 2000 && bedrock > 256,
        "Overworld (0,0) lacks solid terrain: stone={stone} deepslate={deepslate} bedrock={bedrock}"
    );

    // 2. Nether: bedrock floor/roof + netherrack
    let ne_cache = Arc::new(GenCache::new(SEED, false));
    let mut ne_driver = GenDriver::new(ne_cache, "nether", None, 0, 256);
    let ne = ne_driver.generate(ChunkPos::new(0, 0)).expect("nether chunk");
    let ne_counts = count_blocks_in_chunk(&ne.chunk.sections);
    let netherrack = *ne_counts.get("minecraft:netherrack").unwrap_or(&0);
    let ne_bedrock = *ne_counts.get("minecraft:bedrock").unwrap_or(&0);
    assert!(
        netherrack > 1000 && ne_bedrock > 500,
        "Nether (0,0) lacks solid terrain: netherrack={netherrack} bedrock={ne_bedrock}"
    );

    // 3. End: main island end_stone at chunk (0, 0)
    let end_cache = Arc::new(GenCache::new(SEED, false));
    let mut end_driver = GenDriver::new(end_cache, "end", None, 0, 256);
    let end = end_driver.generate(ChunkPos::new(0, 0)).expect("end chunk");
    let end_counts = count_blocks_in_chunk(&end.chunk.sections);
    let end_stone = *end_counts.get("minecraft:end_stone").unwrap_or(&0);
    assert!(
        end_stone > 1000,
        "End (0,0) lacks solid end_stone: end_stone={end_stone}"
    );
}

#[test]
fn custom_26_4_material_rule_without_fallback_clears_unmatched_solid_cells_to_air() {
    let data = WorldgenData::vanilla();
    let mut rs = RandomState::create("minecraft:overworld", 42);
    let mut settings_json = rs.settings_json().clone();
    // 26.4 noise_settings omitting `default_block` with a conditional-only material rule
    // that only paints bedrock at y <= -60 and leaves everything else unmatched.
    let conditional_only_rule = serde_json::json!({
        "type": "minecraft:condition",
        "if_true": {
            "type": "minecraft:vertical_gradient",
            "random_name": "minecraft:bedrock_floor",
            "true_at_and_below": { "above_bottom": 0 },
            "false_at_and_above": { "above_bottom": 5 }
        },
        "then_run": {
            "type": "minecraft:block",
            "result_state": { "Name": "minecraft:bedrock" }
        }
    });
    settings_json["material_rule"] = conditional_only_rule.clone();
    if let Some(obj) = settings_json.as_object_mut() {
        obj.remove("default_block");
    }

    let settings = NoiseGeneratorSettings::from_json_with_data(&settings_json, &data);
    assert!(settings.clear_unmatched_to_air);
    assert!(!settings.default_block.is_air(), "solid sentinel needed during noise fill");

    let rule_source = parse_rule_source_with(&data, &conditional_only_rule).expect("rule parses");
    let biome_source = BiomeSource::from_preset("overworld");
    let mut biome_cache = BiomePaletteCache::new();
    let mut chunk = ProtoChunkSections::new(-64, 384, 0, 0);
    // Fill y = -64..=0 with the solid sentinel block, as `fill_from_noise` would.
    for x in 0..16i32 {
        for z in 0..16i32 {
            for y in -64..=0 {
                chunk.set_surface_block(x, y, z, settings.default_block);
            }
        }
    }
    let mut noise = mc_worldgen::chunk::noise_chunk_for(&rs, &settings, 0, 0, None);
    let sampler = Sampler::from_router(rs.router());
    let system = SurfaceSystem::new(&mut rs, settings.default_block, settings.sea_level)
        .with_clear_unmatched_to_air(settings.clear_unmatched_to_air);
    let mut compiled = rule_source.apply(-64, 384, settings.sea_level, &mut rs);
    system.build_surface(
        rs.seed,
        &biome_source,
        &sampler,
        false,
        &mut chunk,
        &mut noise,
        &mut compiled,
        &mut biome_cache,
    );

    // y = -64 matched the bedrock rule; y = -20 was unmatched and cleared to air.
    assert_eq!(chunk.get(0, -64, 0).block().name(), "minecraft:bedrock");
    assert!(
        chunk.get(0, -20, 0).is_air(),
        "unmatched solid cell must clear to air when default_block is absent, got {}",
        chunk.get(0, -20, 0).block().name()
    );
}

#[test]
fn matching_fluids_26_4_source_property_distinguishes_source_from_flowing() {
    struct SingleBlockLevel(BlockState);
    impl FeatureLevel for SingleBlockLevel {
        fn get_block_state(&self, _pos: BlockPos) -> BlockState { self.0 }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState { blocks::fluid_state_of(self.0) }
        fn set_block(&mut self, _pos: BlockPos, _state: BlockState, _flags: i32) -> bool { false }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool { false }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 { 0 }
        fn min_y(&self) -> i32 { -64 }
        fn height(&self) -> i32 { 384 }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
        fn get_biome(&self, _pos: BlockPos) -> u16 { 0 }
    }

    let pred = BlockPredicate::parse(&serde_json::json!({
        "type": "minecraft:matching_fluids",
        "fluids": "minecraft:water",
        "state": { "source": "true" }
    }));

    let water_block = Block::from_name("minecraft:water").expect("water block");
    let source_water = water_block.default_state();
    let flowing_water = source_water.with_property("level", "3").expect("water level=3");
    let lava_source = Block::from_name("minecraft:lava").unwrap().default_state();

    assert!(pred.test(&SingleBlockLevel(source_water), BlockPos::ZERO));
    assert!(!pred.test(&SingleBlockLevel(flowing_water), BlockPos::ZERO));
    assert!(!pred.test(&SingleBlockLevel(lava_source), BlockPos::ZERO));
    assert!(!pred.test(&SingleBlockLevel(BlockState::AIR), BlockPos::ZERO));
}

#[test]
fn spring_feature_26_4_fluid_state_validates_and_parses() {
    for id in [
        "minecraft:spring_water",
        "minecraft:spring_lava_overworld",
        "minecraft:spring_lava_nether",
        "minecraft:spring_nether_open",
        "minecraft:spring_nether_closed",
        "minecraft:spring_lava_frozen",
    ] {
        let reg = registry::registry();
        assert!(reg.configured_by_id(id).is_some(), "missing spring feature {id}");
    }

    let flowing_doc = serde_json::json!({
        "type": "minecraft:spring_feature",
        "state": {
            "id": "minecraft:water",
            "properties": { "falling": "false", "level": "8", "source": "false" }
        },
        "requires_block_below": true,
        "rock_count": 4,
        "hole_count": 1,
        "valid_blocks": "#minecraft:base_stone_overworld"
    });
    assert!(
        validate_configured_feature(&flowing_doc).is_ok(),
        "26.4 spring_feature with source=false must validate"
    );
    match ConfiguredFeature::parse(&flowing_doc) {
        ConfiguredFeature::Spring(cfg) => {
            assert_eq!(cfg.state.block().name(), "minecraft:water");
            assert_eq!(cfg.state.property("level"), Some("0"));
        }
        other => panic!("expected Spring, got {other:?}"),
    }
}

#[test]
fn large_icicle_icicle_cluster_and_ice_crevasse_place_26_4_blocks() {
    let reg = registry::registry();
    let worldgen = WorldgenContext {
        min_y: -64,
        gen_depth: 384,
        sea_level: 63,
        seed: 20260930,
        use_legacy_random: false,
        climates: Arc::from(mc_worldgen::biome_source::biome_climates()),
    };
    let rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    let biome_source = BiomeSource::from_preset("overworld");

    let packed_ice = blocks::block("minecraft:packed_ice");
    let stone = blocks::block("minecraft:stone");

    // 1. `large_icicle` (`minecraft:large_speleothem` with `base_block: packed_ice`):
    //    Build a cavern from y=10..=34 with stone/packed_ice ceiling & floor.
    let mut chunks = MapChunks::filled(1, -64, 128, |_x, y, _z| {
        if y <= 10 || y >= 35 {
            stone
        } else {
            BlockState::AIR
        }
    });
    let mut level = FeatureRegion::new(&mut chunks, (0, 0), worldgen.clone(), &biome_source, &sampler);
    let large_icicle = reg.configured_by_id("minecraft:large_icicle").expect("large_icicle");
    let mut rng = RandomSource::create(12345);
    let mut placed_any = false;
    for attempt in 0..8 {
        if large_icicle.place_configured(
            &mut level,
            &worldgen,
            reg,
            &mut rng,
            BlockPos::new(8, 22, 8),
        ) {
            placed_any = true;
            break;
        }
        let _ = attempt;
    }
    assert!(placed_any, "large_icicle should place inside a 24-block tall cave");
    let c0 = level.into_source().chunk(0, 0);
    let counts = count_blocks_in_chunk(&c0.sections);
    assert!(
        *counts.get("minecraft:packed_ice").unwrap_or(&0) > 0,
        "large_icicle must place packed_ice, got {counts:?}"
    );
    assert_eq!(
        *counts.get("minecraft:dripstone_block").unwrap_or(&0),
        0,
        "large_icicle must not hardcode dripstone_block"
    );

    // 2. `icicle_cluster` (`minecraft:speleothem_cluster` with `ceiling_only`, `set_attached`, `allow_water_placement: false`):
    let mut chunks2 = MapChunks::filled(1, -64, 128, |_x, y, _z| {
        if y <= 10 || y >= 26 {
            packed_ice
        } else {
            BlockState::AIR
        }
    });
    let mut level2 = FeatureRegion::new(&mut chunks2, (0, 0), worldgen.clone(), &biome_source, &sampler);
    let icicle_cluster = reg.configured_by_id("minecraft:icicle_cluster").expect("icicle_cluster");
    let mut rng2 = RandomSource::create(777);
    assert!(icicle_cluster.place_configured(
        &mut level2,
        &worldgen,
        reg,
        &mut rng2,
        BlockPos::new(8, 18, 8),
    ));
    let c2 = level2.into_source().chunk(0, 0);
    let mut icicles_down = 0usize;
    let mut icicles_up = 0usize;
    let mut attached_icicles = 0usize;
    for y in 11..26 {
        for x in 0..16usize {
            for z in 0..16usize {
                let st = c2.sections.get(x, y, z);
                if st.block().name() == "minecraft:icicle" {
                    match st.property("vertical_direction") {
                        Some("down") => icicles_down += 1,
                        Some("up") => icicles_up += 1,
                        _ => {}
                    }
                    if st.property("attached") == Some("true") {
                        attached_icicles += 1;
                    }
                }
            }
        }
    }
    assert!(icicles_down > 0, "icicle_cluster must place ceiling icicles");
    assert_eq!(icicles_up, 0, "icicle_cluster is ceiling_only and must not place floor stalagmites");
    assert!(attached_icicles > 0, "icicle_cluster base_block_transformer=set_attached must set attached=true");

    // 3. `ice_crevasse` (`minecraft:crevasse`):
    //    Solid packed_ice floor up to y=30 with air above.
    let mut chunks3 = MapChunks::filled(2, -64, 128, |_x, y, _z| {
        if y <= 30 {
            packed_ice
        } else {
            BlockState::AIR
        }
    });
    let mut level3 = FeatureRegion::new(&mut chunks3, (0, 0), worldgen.clone(), &biome_source, &sampler);
    let ice_crevasse = reg.configured_by_id("minecraft:ice_crevasse").expect("ice_crevasse");
    let mut rng3 = RandomSource::create(999);
    assert!(ice_crevasse.place_configured(
        &mut level3,
        &worldgen,
        reg,
        &mut rng3,
        BlockPos::new(8, 30, 8),
    ));
    let c3 = level3.into_source().chunk(0, 0);
    let counts3 = count_blocks_in_chunk(&c3.sections);
    assert!(
        *counts3.get("minecraft:brittle_ice").unwrap_or(&0) > 0,
        "ice_crevasse must cap surface with brittle_ice, got {counts3:?}"
    );
    assert!(
        *counts3.get("minecraft:water").unwrap_or(&0) > 0,
        "ice_crevasse must fill lower basin with water, got {counts3:?}"
    );
}

#[test]
fn overworld_26_4_generates_natural_ice_caves_with_ice_terrain() {
    const SEED: i64 = 23559644;
    let rs = RandomState::create("minecraft:overworld", SEED);
    let sampler = Sampler::from_router(rs.router());
    let biome_source = BiomeSource::from_preset("overworld");
    let ice_caves_id = mc_worldgen::biome_source::biome_id_for("minecraft:ice_caves");

    // Scan underground Overworld chunks (y = 0, quart y = 0) in a grid to locate natural ice_caves.
    let mut ice_chunks: Vec<ChunkPos> = Vec::new();
    'search: for r in (0..=160i32).step_by(4) {
        for cz in (-r..=r).step_by(4) {
            for cx in (-r..=r).step_by(4) {
                if cx.abs() != r && cz.abs() != r {
                    continue;
                }
                let qx = cx * 4 + 2;
                let qz = cz * 4 + 2;
                if biome_source.get_noise_biome(qx, 0, qz, &sampler) == ice_caves_id {
                    ice_chunks.push(ChunkPos::new(cx, cz));
                    if ice_chunks.len() >= 4 {
                        break 'search;
                    }
                }
            }
        }
    }
    assert!(
        !ice_chunks.is_empty(),
        "seed {SEED} must naturally generate minecraft:ice_caves underground in Overworld"
    );

    // Generate the discovered ice_caves chunks through the full 26.4 pipeline and assert
    // both the stored biome palette and real Ice Caves terrain blocks (`packed_ice`, `calcite`).
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache, "overworld", None, -64, 384);
    let mut total_packed_ice = 0usize;
    let mut total_calcite = 0usize;
    let mut saw_ice_biome_in_palette = false;
    for pos in &ice_chunks {
        let generated = driver.generate(*pos).expect("ice_caves chunk generates");
        let qx = pos.x * 4 + 2;
        let qz = pos.z * 4 + 2;
        if generated.chunk.sections.get_noise_biome(qx, 0, qz) == ice_caves_id {
            saw_ice_biome_in_palette = true;
        }
        let counts = count_blocks_in_chunk(&generated.chunk.sections);
        total_packed_ice += *counts.get("minecraft:packed_ice").unwrap_or(&0);
        total_calcite += *counts.get("minecraft:calcite").unwrap_or(&0);
    }
    assert!(
        saw_ice_biome_in_palette,
        "generated chunks {ice_chunks:?} must store minecraft:ice_caves in their biome palette"
    );
    assert!(
        total_packed_ice > 100 && total_calcite > 100,
        "natural ice_caves chunks {ice_chunks:?} must generate packed_ice and calcite bands: packed_ice={total_packed_ice} calcite={total_calcite}"
    );
}
