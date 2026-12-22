//! Pending block and fluid ticks persist with their chunk (`SerializableChunkData`: `block_ticks`/`fluid_ticks`
//! lists of `SavedTick` entries, `SavedTick`: `i` the type, `x`/`y`/`z`, `t` the delay, `p` the priority).
//! A chunk written with ticks must read back with the same ticks, and a chunk without any writes no key.

use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange, SavedTick};
use mc_world::{chunk_from_nbt, chunk_to_nbt};

#[test]
fn pending_ticks_round_trip_through_chunk_nbt() {
    let pos = ChunkPos::new(-2, 2);
    let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
    let block = |x: i32, y: i32, z: i32| SavedTick {
        name: "minecraft:oak_leaves".to_string(),
        pos: BlockPos::new(x, y, z),
        delay: 1,
        priority: 0,
        extra: None,
    };
    chunk.block_ticks = vec![block(-28, 77, 47), block(-27, 80, 46)];
    chunk.fluid_ticks = vec![SavedTick {
        name: "minecraft:flowing_water".to_string(),
        pos: BlockPos::new(-20, 70, 40),
        delay: 5,
        priority: 0,
        extra: None,
    }];

    let tag = chunk_to_nbt(&chunk);
    let back = chunk_from_nbt(&tag, HeightRange::OVERWORLD).expect("read").expect("chunk");
    assert_eq!(back.block_ticks, chunk.block_ticks);
    assert_eq!(back.fluid_ticks, chunk.fluid_ticks);
    // The keys are the lists, not part of the unknown `extra` the chunk preserves verbatim.
    assert!(back.extra.get_list("block_ticks").is_none());
    assert!(back.extra.get_list("fluid_ticks").is_none());
}

#[test]
fn chunk_without_pending_ticks_writes_no_tick_keys() {
    let chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
    let tag = chunk_to_nbt(&chunk);
    assert!(tag.get_list("block_ticks").is_none());
    assert!(tag.get_list("fluid_ticks").is_none());
}
