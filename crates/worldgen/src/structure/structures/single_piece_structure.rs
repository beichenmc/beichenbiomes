//! `SinglePieceStructure`
//! (39 lines): the base for structures that place exactly one piece
//! (desert pyramid, jungle temple, igloo, swamp hut, shipwreck, ocean ruin,
//! ruined portal, buried treasure, nether fossil, end city, ...).

use crate::random_state::RandomState;
use crate::structure::piece::StructurePiece;
use crate::structure::{on_top_of_chunk_center, GenerationContext, GenerationStub, HeightmapType};

/// `SinglePieceStructure.PieceConstructor`
/// (`SinglePieceStructure`): `construct(WorldgenRandom random,
/// int x, int z)`.
pub trait PieceConstructor {
    fn construct(
        &self,
        random: &mut mc_random::WorldgenRandom,
        x: i32,
        z: i32,
    ) -> Box<dyn StructurePiece>;
}

/// `SinglePieceStructure.findGenerationPoint`
/// (`SinglePieceStructure`): `getLowestY(context, width, depth)`
/// must be at or above sea level, then the single piece is placed on the chunk
/// centre at `WORLD_SURFACE_WG`.
pub fn find_generation_point<'a>(
    constructor: &'a dyn PieceConstructor,
    width: i32,
    depth: i32,
    ctx: &GenerationContext,
    random: &'a mut mc_random::WorldgenRandom,
    rs: &'a mut RandomState,
) -> Option<GenerationStub<'a>> {
    // `getLowestY(context, width, depth) < context.chunkGenerator().getSeaLevel()`
    // (`SinglePieceStructure`).
    let min_x = ctx.chunk_pos.x << 4;
    let min_z = ctx.chunk_pos.z << 4;
    if ctx.lowest_y(min_x, min_z, width, depth, rs) < ctx.chunk_generator.sea_level() {
        return None;
    }
    // `onTopOfChunkCenter(context, WORLD_SURFACE_WG, builder -> generatePieces(...))`
    // (`SinglePieceStructure`), `generatePieces`.
    on_top_of_chunk_center(ctx, HeightmapType::WorldSurfaceWg, rs, move |builder, _rs| {
        builder.add_piece(constructor.construct(random, min_x, min_z));
    })
}
