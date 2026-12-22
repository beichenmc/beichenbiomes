//! Structure: biome acceptance precedes the piece consumer.
//! Existing `structures.rs` fixtures pin the materialized starts against vanilla 26.3.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use mc_worldgen::biome_source::BiomeSource;
use mc_worldgen::climate::Sampler;
use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::registry;
use mc_worldgen::structure::world::{ChunkGeneratorAccess, HeightAccessor, HeightmapType, NoiseColumn};
use mc_worldgen::structure::{generate_start, GenerationContext, GenerationStub, StructureBehavior, StructureRef, TerrainAdjustment};

struct ConsumerProbe(AtomicUsize);

impl StructureBehavior for ConsumerProbe {
    fn type_id(&self) -> &'static str { "test:consumer" }

    fn find_generation_point<'a>(
        &'a self,
        _ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        _rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        Some(GenerationStub::deferred(BlockPos::new(8, 64, 8), move |_| {
            self.0.fetch_add(1, Ordering::Relaxed);
            random.next_int_bound(17);
        }))
    }
}

#[test]
fn biome_rejection_does_not_run_piece_consumer() {
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset("overworld");
    let mut rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    let behavior = ConsumerProbe(AtomicUsize::new(0));
    let structure = StructureRef { id: "test:consumer".into(), terrain_adaptation: TerrainAdjustment::None };
    for (accepted, expected_calls) in [(false, 0), (true, 1), (false, 1)] {
        let ctx = GenerationContext {
            chunk_generator: &generator,
            biome_source: &generator.biome_source,
            sampler: &sampler,
            templates: &registry.templates,
            structures: registry,
            seed: 20260930,
            chunk_pos: ChunkPos::new(0, 0),
            height_accessor: HeightAccessor::new(-64, 384),
            valid_biome: &|_| accepted,
        };
        // An empty accepted builder is still an invalid start, but its consumer must have run once.
        let start = generate_start(&structure, &behavior, ctx.seed, ctx.chunk_pos, 0, &ctx, &mut rs);
        assert!(!start.is_valid());
        assert_eq!(behavior.0.load(Ordering::Relaxed), expected_calls);
    }
}

struct HeightProbe {
    generator: NoiseChunkGenerator,
    calls: Cell<usize>,
}

impl ChunkGeneratorAccess for HeightProbe {
    fn sea_level(&self) -> i32 { 63 }
    fn min_y(&self) -> i32 { -64 }
    fn gen_depth(&self) -> i32 { 384 }
    fn biome_source(&self) -> &BiomeSource { &self.generator.biome_source }
    fn get_base_height(&self, x: i32, z: i32, ty: HeightmapType, accessor: &HeightAccessor, rs: &mut RandomState) -> i32 {
        self.calls.set(self.calls.get() + 1);
        self.generator.get_base_height(x, z, ty, accessor, rs)
    }
    fn get_base_column(&self, _: i32, _: i32, _: &HeightAccessor, _: &mut RandomState) -> NoiseColumn {
        panic!("jigsaw anchor must not generate a terrain column")
    }
}

#[test]
fn every_rejected_jigsaw_and_shipwreck_only_queries_its_anchor_height() {
    let registry = registry::global();
    let generator = HeightProbe {
        generator: NoiseChunkGenerator::from_preset("overworld"),
        calls: Cell::new(0),
    };
    let mut rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    let mut checked = 0;
    for entry in registry.structures() {
        if !matches!(entry.behavior.type_id(), "minecraft:jigsaw" | "minecraft:shipwreck") { continue; }
        generator.calls.set(0);
        let ctx = GenerationContext {
            chunk_generator: &generator,
            biome_source: generator.biome_source(),
            sampler: &sampler,
            templates: &registry.templates,
            structures: registry,
            seed: 20260930,
            chunk_pos: ChunkPos::new(0, 0),
            height_accessor: HeightAccessor::new(-64, 384),
            valid_biome: &|_| false,
        };
        let structure = StructureRef { id: entry.id.clone(), terrain_adaptation: entry.terrain_adaptation() };
        let start = generate_start(&structure, entry.behavior.as_ref(), ctx.seed, ctx.chunk_pos, 0, &ctx, &mut rs);
        assert!(!start.is_valid(), "{} must be rejected", entry.id);
        assert!(generator.calls.get() <= 1, "{} expanded children before accepting its biome ({} height queries)", entry.id, generator.calls.get());
        checked += 1;
    }
    assert!(checked >= 10, "cover every jigsaw-backed structure, not only villages");
}

#[test]
fn deferred_consumer_runs_once_and_ready_builder_is_preserved() {
    let calls = Cell::new(0);
    let stub = GenerationStub::deferred(BlockPos::new(1, 2, 3), |_| calls.set(calls.get() + 1));
    assert_eq!(calls.get(), 0);
    assert!(stub.into_pieces().is_empty());
    assert_eq!(calls.get(), 1);
    let mut builder = mc_worldgen::structure::StructurePiecesBuilder::new();
    builder.add_piece(Box::new(mc_worldgen::structure::structures::buried_treasure::BuriedTreasurePiece::new(BlockPos::new(1, 2, 3))));
    let stub = GenerationStub::ready(BlockPos::new(1, 2, 3), builder);
    assert_eq!(stub.into_pieces().pieces.len(), 1);
}

#[test]
fn accepted_structure_existence_check_does_not_assemble_pieces() {
    // Pinned 26.3 Probe structure-starts, seed 20260930, rect -32 -32 31 31:
    // village_desert at (-15, -32), 87 pieces. Existence checks validate its
    // anchor but must not build those pieces (StructureCheck).
    let registry = registry::global();
    let generator = HeightProbe {
        generator: NoiseChunkGenerator::from_preset("overworld"),
        calls: Cell::new(0),
    };
    let mut rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    assert!(mc_worldgen::structure::check::can_create_structure(
        registry,
        &generator,
        &mut rs,
        &sampler,
        20260930,
        ChunkPos::new(-15, -32),
        "minecraft:village_desert",
    ));
    assert_eq!(generator.calls.get(), 1, "existence checks only sample the anchor");
}
