//! 26.3 LevelChunkSection: incremental and reconstructed counters.

use mc_data::block::{Block, BlockState, state_count};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::{chunk_from_nbt, chunk_to_nbt, ContainerKind, PalettedContainer, Section};

fn counts(section: &Section) -> [u16; 4] {
    [section.non_empty_block_count, section.fluid_count,
        section.ticking_block_count, section.ticking_fluid_count]
}

fn contribution(state: BlockState) -> [u16; 4] {
    let p = state.physics();
    if state.is_air() {
        [0; 4]
    } else {
        [1, p.has_fluid as u16, p.randomly_ticking as u16,
            (p.has_fluid && p.fluid_randomly_ticking) as u16]
    }
}

#[test]
fn every_state_transition_maintains_vanilla_section_counters() {
    let mut section = Section::empty();
    let mut previous = BlockState::AIR;
    // One cell cycles through the complete registry, including state-specific
    // gates (mature crops, persistent leaves, waterlogged blocks and fluids).
    for id in 0..state_count() {
        let state = BlockState::from_id(id as u16).unwrap();
        assert_eq!(section.set_block(3, 7, 11, state), previous);
        let want = contribution(state);
        assert_eq!(counts(&section), want, "state {}", id);
        assert_eq!(section.is_randomly_ticking(), want[2] != 0 || want[3] != 0);
        // A no-op write must not drift any of the four counters.
        assert_eq!(section.set_block(3, 7, 11, state), state);
        assert_eq!(counts(&section), want);
        previous = state;
    }
    section.set_block(3, 7, 11, BlockState::AIR);
    assert_eq!(counts(&section), [0; 4]);
    assert!(!section.is_randomly_ticking());
}

#[test]
fn construction_and_nbt_decode_reconstruct_counts_before_mutation() {
    let mut states = PalettedContainer::new(ContainerKind::Blocks, BlockState::AIR.0);
    let names = ["minecraft:stone", "minecraft:grass_block", "minecraft:lava", "minecraft:water"];
    let mut want = [0u16; 4];
    for (x, name) in names.iter().enumerate() {
        let state = Block::from_name(name).unwrap().default_state();
        states.set(x, 0, 0, state.0);
        for (total, n) in want.iter_mut().zip(contribution(state)) {
            *total += n;
        }
    }
    let section = Section::new(states, PalettedContainer::new(ContainerKind::Biomes, 0));
    assert_eq!(counts(&section), want);
    assert!(section.is_randomly_ticking());
    let mut chunk = Chunk::new(ChunkPos::new(-1, 2), HeightRange::OVERWORLD);
    let index = chunk.section_index(0).unwrap();
    chunk.set_section(index, Some(std::sync::Arc::new(section)));
    assert_eq!(chunk.random_tick_section_mask, 1u32 << index);
    let tag = chunk_to_nbt(&chunk);
    let mut decoded = chunk_from_nbt(&tag, chunk.range).unwrap().unwrap();
    assert_eq!(decoded.random_tick_section_mask, 1u32 << index);
    assert_eq!(counts(decoded.sections[index].as_ref().unwrap()), want);
    for x in 0..names.len() {
        decoded.set_block(BlockPos::new(-16 + x as i32, 0, 32), BlockState::AIR);
    }
    let section = decoded.sections[index].as_ref().unwrap();
    assert_eq!(counts(section), [0; 4]);
    assert!(!section.is_randomly_ticking());
    assert_eq!(decoded.random_tick_section_mask, 0);
}
