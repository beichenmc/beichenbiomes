//! `LevelChunk.postProcessGeneration` (LevelChunk): the replay
//! that runs when a proto chunk is promoted to a full chunk.
//!
//! Worldgen only records the marks (`ProtoChunk.markPosForPostProcessing`,
//! `ProtoChunk`): `StructurePiece.placeBlock` for
//! `SHAPE_CHECK_BLOCKS`, the feature `markAboveForPostProcessing` /
//! `markPosForPostProcessing` calls, carvers, multiface spreads and the
//! `WorldGenRegion.setBlock` post-process position. The marks travel with
//! the chunk (`Chunk::post_processing`, persisted as `PostProcessing`), and
//! the replay runs here, once per chunk, when the chunk is promoted and its
//! neighbours are final — the port's equivalent of
//! `ChunkMap.prepareTickingChunk` (ChunkMap), gated in
//! `World::take_post_process_ready`.
//!
//! Both halves run: the marked fluids tick (`fluidState.tick` /
//! `LiquidBlock` ticks, LevelChunk) and every other mark takes
//! the neighbour-shape pass. The replay's fluid scheduling needs the
//! chunk's tick containers registered first — vanilla's
//! `registerTickContainerInLevel` runs at FULL (ChunkStatusTasks),
//! before `prepareTickingChunk`'s replay (ChunkMap).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::blocks::update_shape;
use crate::update::flags;

/// `level.setBlock(blockPos, blockStateNew, 276)` (LevelChunk):
/// `UPDATE_INVISIBLE | UPDATE_KNOWN_SHAPE | UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS`.
/// No client update, no neighbour update and no shape cascade: the chunk
/// is sent after the replay, so clients see the settled state.
pub const POST_PROCESS_FLAGS: u32 =
    flags::UPDATE_INVISIBLE | flags::UPDATE_KNOWN_SHAPE | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS;

/// Replay the marks of the chunk at `pos` (`LevelChunk.postProcessGeneration`):
/// sections in index order, each section's marks in insertion order, every
/// mark cleared once its section is done. Chunks that are not resident or
/// hold no marks are left alone.
pub fn post_process_generation(server: &mut impl LevelAccess, pos: ChunkPos) {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::Postprocess);
    let Some(lc) = server.world().chunk(pos) else {
        return;
    };
    if !lc.chunk.has_post_processing() {
        return;
    }
    let min_section = lc.chunk.range.min_section();
    let section_count = lc.chunk.range.section_count();
    let base_x = pos.x * 16;
    let base_z = pos.z * 16;
    let mut dry_leaf_batch: [(BlockPos, mc_data::block::Block); 32] =
        [(BlockPos::new(0, 0, 0), mc_data::block::Block(0)); 32];
    for section in 0..section_count {
        let section_y = min_section + section as i32;
        let base_y = section_y * 16;
        // Index loop over the live list: `postProcessingSection.iterator()`
        // (LevelChunk) sees marks appended while it runs.
        let mut index = 0;
        loop {
            let mut dry_leaf_len = 0usize;
            let mut slow_item: Option<(BlockPos, BlockState, bool)> = None;
            {
                let behaviors = server.behaviors();
                let Some(lc) = server.world().chunk(pos) else {
                    break;
                };
                let marks = lc.chunk.post_processing_section(section);
                let sec_opt = lc.chunk.sections[section].as_deref();
                while index < marks.len() {
                    let packed = marks[index] as i32;
                    index += 1;
                    let lx = (packed & 15) as usize;
                    let ly = ((packed >> 4) & 15) as usize;
                    let lz = ((packed >> 8) & 15) as usize;
                    let state = match sec_opt {
                        Some(sec) => sec.get_block(lx, ly, lz),
                        None => BlockState::AIR,
                    };
                    if state.is_air() {
                        continue;
                    }
                    let has_fluid = state.physics().has_fluid;
                    let is_liquid = crate::fluid::is_liquid_block(state);
                    if !has_fluid && !is_liquid {
                        if behaviors.is_shape_noop(state) {
                            continue;
                        }
                        if !crate::blocks::is_waterlogged_reschedule_state(state)
                            && behaviors.shape_route(state.block())
                                == crate::blocks::ShapeRoute::ByKind(crate::blocks::Kind::Leaf)
                        {
                            let block_pos =
                                BlockPos::new(base_x + lx as i32, base_y + ly as i32, base_z + lz as i32);
                            let cur = crate::blocks::leaves::leaf_own_distance(state);
                            let mut disagreed = false;
                            let mut need_cross = false;
                            if lx > 0 && lx < 15 && ly > 0 && ly < 15 && lz > 0 && lz < 15 {
                                // Fast interior section check: all 6 faces live in `sec`.
                                let sec = sec_opt.unwrap();
                                for d in dir::UPDATE_SHAPE_ORDER {
                                    let (dx, dy, dz) = dir::step(d);
                                    let nb = sec.get_block(
                                        (lx as i32 + dx) as usize,
                                        (ly as i32 + dy) as usize,
                                        (lz as i32 + dz) as usize,
                                    );
                                    if cur != crate::blocks::leaves::leaf_neighbor_distance(nb) + 1 {
                                        disagreed = true;
                                        break;
                                    }
                                }
                            } else {
                                for d in dir::UPDATE_SHAPE_ORDER {
                                    let (dx, dy, dz) = dir::step(d);
                                    let nx = lx as i32 + dx;
                                    let nz = lz as i32 + dz;
                                    if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
                                        need_cross = true;
                                        continue;
                                    }
                                    let nb = lc.chunk.get_block(BlockPos::new(
                                        block_pos.x + dx,
                                        block_pos.y + dy,
                                        block_pos.z + dz,
                                    ));
                                    if cur != crate::blocks::leaves::leaf_neighbor_distance(nb) + 1 {
                                        disagreed = true;
                                        break;
                                    }
                                }
                            }
                            if disagreed {
                                dry_leaf_batch[dry_leaf_len] = (block_pos, state.block());
                                dry_leaf_len += 1;
                                if dry_leaf_len == dry_leaf_batch.len() {
                                    break;
                                }
                                continue;
                            }
                            if !need_cross {
                                continue;
                            }
                            // Only cross-chunk leaf faces remain to check.
                            slow_item = Some((block_pos, state, true));
                            break;
                        }
                    }
                    let block_pos =
                        BlockPos::new(base_x + lx as i32, base_y + ly as i32, base_z + lz as i32);
                    slow_item = Some((block_pos, state, false));
                    break;
                }
            }
            for &(bp, blk) in &dry_leaf_batch[..dry_leaf_len] {
                server.schedule_block_tick(bp, blk, 1, 0);
            }
            if let Some((block_pos, state, leaf_cross_only)) = slow_item {
                if leaf_cross_only {
                    let cur = crate::blocks::leaves::leaf_own_distance(state);
                    for d in dir::UPDATE_SHAPE_ORDER {
                        let (dx, dy, dz) = dir::step(d);
                        let nx = (block_pos.x & 15) + dx;
                        let nz = (block_pos.z & 15) + dz;
                        if (0..16).contains(&nx) && (0..16).contains(&nz) {
                            continue;
                        }
                        let nb = server.get_block(BlockPos::new(
                            block_pos.x + dx,
                            block_pos.y + dy,
                            block_pos.z + dz,
                        ));
                        if cur != crate::blocks::leaves::leaf_neighbor_distance(nb) + 1 {
                            server.schedule_block_tick(block_pos, state.block(), 1, 0);
                            break;
                        }
                    }
                } else {
                    // `FluidState fluidState = blockState.getFluidState(); if (!fluidState.isEmpty())
                    // fluidState.tick(level, blockPos, blockState)` (LevelChunk). The
                    // branch below keeps the pre-tick `blockState`, as vanilla does.
                    if let Some(kind) = crate::fluid::FluidKind::of(state) {
                        crate::fluid::tick(server, block_pos, state, kind);
                    }
                    if crate::fluid::is_liquid_block(state) {
                        // `blockState.getBlock() instanceof LiquidBlock` → `blockState.tick(...)`
                        // (LevelChunk): the liquid tick, not the shape pass.
                        crate::fluid::liquid_block_tick(server, block_pos, state);
                    } else {
                        // `Block.updateFromNeighbourShapes` (Block) on the pre-tick state.
                        let next = update_from_neighbour_shapes(server, block_pos, state);
                        if next != state {
                            server.set_block(block_pos, next, POST_PROCESS_FLAGS);
                        }
                    }
                }
            } else if dry_leaf_len == 0 {
                break;
            }
        }
        if let Some(lc) = server.world_mut().chunk_mut(pos) {
            lc.chunk.take_post_processing(section);
        }
    }
}

/// `ProtoChunk.unpackOffsetCoordinates` (ProtoChunk): the
/// packed `dx | dy << 4 | dz << 8` offset inside the section at `section_y`.
#[allow(dead_code)]
fn unpack(chunk: ChunkPos, section_y: i32, packed: u16) -> BlockPos {
    let packed = packed as i32;
    BlockPos::new(
        chunk.x * 16 + (packed & 15),
        section_y * 16 + ((packed >> 4) & 15),
        chunk.z * 16 + ((packed >> 8) & 15),
    )
}

/// `Block.updateFromNeighbourShapes` (Block): `updateShape`
/// for each face in `BlockBehaviour.UPDATE_SHAPE_ORDER`
/// (BlockBehaviour), each time with the neighbour read from the
/// level at that moment. The cell itself is written by the caller.
pub(crate) fn update_from_neighbour_shapes(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
) -> BlockState {
    // `AirBlock` and any state whose `updateShape` is provably a side-effect-free
    // identity cannot change across the six face dispatches: skip all six lookups.
    if state.is_air() || server.behaviors().is_shape_noop(state) {
        return state;
    }
    // Fast inline path for dry leaves (the dominant post-processing mark in forested worlds):
    // skips 6× `#[inline(never)]` `update_shape_dyn` vtable calls and stops at the first
    // disagreeing face (`schedule_block_tick` deduplicates `(pos, block)` anyway, and no other
    // block is visited between faces 0..5, so scheduled tick contents and relative order match
    // bit-for-bit).
    if !crate::blocks::is_waterlogged_reschedule_state(state)
        && server.behaviors().shape_route(state.block())
            == crate::blocks::ShapeRoute::ByKind(crate::blocks::Kind::Leaf)
    {
        let cur = crate::blocks::leaves::leaf_own_distance(state);
        for d in dir::UPDATE_SHAPE_ORDER {
            let (dx, dy, dz) = dir::step(d);
            let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let neighbour_state = server.get_block(neighbour);
            if cur != crate::blocks::leaves::leaf_neighbor_distance(neighbour_state) + 1 {
                server.schedule_block_tick(pos, state.block(), 1, 0);
                break;
            }
        }
        return state;
    }
    let mut next = state;
    for d in dir::UPDATE_SHAPE_ORDER {
        let (dx, dy, dz) = dir::step(d);
        let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let neighbour_state = server.get_block(neighbour);
        next = update_shape(server, pos, next, d, neighbour, neighbour_state);
    }
    next
}
