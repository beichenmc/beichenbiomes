//! Worldgen-scheduled ticks reach the chunk they belong to (`ProtoChunk` tick containers → `LevelChunk`, the
//! `WorldGenRegion` schedule path, WorldGenRegion): a leaf's distance update (LeavesBlock,
//! delay 1) and a fluid's `scheduleTick(pos, fluid, 0)` (SpringFeature, GeodeFeature,
//! StructurePiece), both NORMAL priority.

use beichen_world::chunkgen::proto_to_chunk;
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::SavedTick;
use mc_worldgen::chunk::ProtoChunkSections;
use mc_worldgen::feature::region::FeatureChunk;

fn default_state(name: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state()
}

#[test]
fn pending_leaf_and_fluid_ticks_become_chunk_ticks() {
    let pos = ChunkPos::new(0, 0);
    let mut sections = ProtoChunkSections::new(-64, 384, pos.x, pos.z);
    let leaf = BlockPos::new(3, 70, 5);
    let water = BlockPos::new(7, 65, 9);
    let dry = BlockPos::new(8, 65, 9);
    sections.set(3, 70, 5, default_state("minecraft:oak_leaves"));
    sections.set(7, 65, 9, default_state("minecraft:water"));
    sections.set(8, 65, 9, default_state("minecraft:stone"));

    let mut proto = FeatureChunk::new(sections);
    proto.pending_leaf_ticks.push(leaf);
    proto.pending_fluid_ticks.push(water);
    // A position whose fluid is gone schedules nothing.
    proto.pending_fluid_ticks.push(dry);

    let chunk = proto_to_chunk(pos, &proto);
    assert_eq!(
        chunk.block_ticks,
        vec![SavedTick { name: "minecraft:oak_leaves".into(), pos: leaf, delay: 1, priority: 0, extra: None }]
    );
    assert_eq!(
        chunk.fluid_ticks,
        vec![SavedTick { name: "minecraft:water".into(), pos: water, delay: 0, priority: 0, extra: None }]
    );
}
