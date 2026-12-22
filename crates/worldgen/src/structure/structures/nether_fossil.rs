//! `NetherFossilStructure`
//! (62 lines) and `NetherFossilPieces` (116 lines): a random fossil
//! template snapped onto the first solid floor above the lava sea, plus the
//! `placeDriedGhast` pass.

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, SingleThreadedRandomSource, WorldgenRandom};
use serde_json::Value;

use crate::feature::providers::HeightProvider;
use crate::random_state::RandomState;
use crate::structure::piece::{Direction, Mirror, PieceState, Rotation, StructurePiece};
use crate::structure::processor::{BlockIgnoreProcessor, Processor};
use crate::structure::structures::igloo::shared_template::TemplatePieceBase;
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, StructureBehavior, StructureLevel,
};

/// `NetherFossilPieces.FOSSILS` (`NetherFossilPieces`).
const FOSSILS: [&str; 14] = [
    "minecraft:nether_fossils/fossil_1",
    "minecraft:nether_fossils/fossil_2",
    "minecraft:nether_fossils/fossil_3",
    "minecraft:nether_fossils/fossil_4",
    "minecraft:nether_fossils/fossil_5",
    "minecraft:nether_fossils/fossil_6",
    "minecraft:nether_fossils/fossil_7",
    "minecraft:nether_fossils/fossil_8",
    "minecraft:nether_fossils/fossil_9",
    "minecraft:nether_fossils/fossil_10",
    "minecraft:nether_fossils/fossil_11",
    "minecraft:nether_fossils/fossil_12",
    "minecraft:nether_fossils/fossil_13",
    "minecraft:nether_fossils/fossil_14",
];

/// `NetherFossilPieces.NetherFossilPiece` (`NetherFossilPieces`).
pub struct NetherFossilPiece {
    state: PieceState,
    base: TemplatePieceBase,
}

impl NetherFossilPiece {
    /// `NetherFossilPiece(...)` ctor (`NetherFossilPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_location: &str,
        position: BlockPos,
        rotation: Rotation,
    ) -> Self {
        let settings = make_settings(rotation);
        let template = templates
            .get_or_create(template_location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(&template, position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(template_location.to_string(), template, settings, position),
        }
    }

    /// `placeDriedGhast` (`NetherFossilPieces`): 50% chance of a
    /// dried ghast at a positional-random spot on the fossil's bottom layer.
    fn place_dried_ghast(
        &self,
        level: &mut dyn StructureLevel,
        level_seed: i64,
        chunk_bb: &BoundingBox,
    ) {
        let fossil_bb = crate::structure::structures::igloo::shared_template::template_bounding_box(
            &self.base.template,
            self.base.template_position.get(),
            &self.base.place_settings.borrow(),
        );
        let center = fossil_bb.get_center();
        // `RandomSource.createThreadLocalInstance(level.getSeed())`
        // (`NetherFossilPieces`).
        let mut positional_random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(level_seed))
            .fork_positional()
            .at(center.x, center.y, center.z);
        if positional_random.next_float() < 0.5 {
            let x = fossil_bb.min_x + positional_random.next_int_bound(fossil_bb.x_span());
            let y = fossil_bb.min_y;
            let z = fossil_bb.min_z + positional_random.next_int_bound(fossil_bb.z_span());
            let random_pos = BlockPos::new(x, y, z);
            if level.block_state(random_pos).is_air() && chunk_bb.is_inside_pos(random_pos) {
                let rotation = Rotation::ALL[positional_random.next_int_bound(4) as usize];
                let state = crate::structure::piece::rotate_state(
                    crate::structure::piece::block("minecraft:dried_ghast").default_state(),
                    rotation,
                );
                level.set_block_state(random_pos, state);
            }
        }
    }
}

/// `makeSettings` (`NetherFossilPieces`).
fn make_settings(rotation: Rotation) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.mirror = Mirror::None;
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor {
        blocks: vec![
            "minecraft:structure_block".to_string(),
            "minecraft:air".to_string(),
        ],
    }));
    settings
}

/// `addPieces` (`NetherFossilPieces`).
pub fn add_pieces(
    templates: &StructureTemplateManager,
    accessor: &mut dyn crate::structure::piece::StructurePieceAccessor,
    random: &mut WorldgenRandom,
    position: BlockPos,
) {
    let next_rotation = Rotation::ALL[random.next_int_bound(4) as usize];
    let template_location = FOSSILS[random.next_int_bound(FOSSILS.len() as i32) as usize];
    accessor.add_piece(Box::new(NetherFossilPiece::new(
        templates,
        template_location,
        position,
        next_rotation,
    )));
}

impl StructurePiece for NetherFossilPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.NETHER_FOSSIL`.
    fn get_type_name(&self) -> &'static str {
        "NeFo"
    }

    /// `NetherFossilPiece.postProcess` (`NetherFossilPieces`).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        let fossil_bb = crate::structure::structures::igloo::shared_template::template_bounding_box(
            &self.base.template,
            self.base.template_position.get(),
            &self.base.place_settings.borrow(),
        );
        // `chunkBB.encapsulate(fossilBB)` (`NetherFossilPieces`): the
        // trait hands `chunk_bb` as a shared reference, so the extension is
        // applied to a local copy for this piece's own follow-up step.
        let mut work_bb = *chunk_bb;
        work_bb.encapsulate(&fossil_bb);
        self.base.post_process_template(
            &self.state,
            level,
            random,
            &work_bb,
            reference_pos,
            |_marker, _pos, _level, _random, _bb| {},
        );
        let seed = level.seed();
        self.place_dried_ghast(level, seed, &work_bb);
    }
}

/// `NetherFossilStructure` (`NetherFossilStructure`).
pub struct NetherFossilStructure {
    /// `height` (`NetherFossilStructure`).
    pub height: HeightProvider,
}

impl NetherFossilStructure {
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let height = v
            .get("height")
            .ok_or("nether_fossil without `height`")?;
        Ok(Self {
            height: parse_height_provider(height)?,
        })
    }
}

/// `HeightProvider.CODEC` for the nether-fossil JSON shape
/// (`HeightProvider.CODEC`, `providers.rs:425`).
fn parse_height_provider(v: &Value) -> Result<HeightProvider, String> {
    HeightProvider::parse(v)
}

impl StructureBehavior for NetherFossilStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:nether_fossil"
    }

    /// `NetherFossilStructure.findGenerationPoint`
    /// (`NetherFossilStructure`): sample the height provider, then
    /// descend until an air block sits above soul sand or a sturdy face.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let block_x = (ctx.chunk_pos.x << 4) + random.next_int_bound(16);
        let block_z = (ctx.chunk_pos.z << 4) + random.next_int_bound(16);
        let sea_level = ctx.chunk_generator.sea_level();
        // `new WorldGenerationContext(chunkGenerator, heightAccessor)`
        // (`WorldGenerationContext`).
        let min_gen_y = ctx.height_accessor.min_y().max(ctx.chunk_generator.min_y());
        let gen_depth = ctx.height_accessor.height().min(ctx.chunk_generator.gen_depth());
        // `this.height.sample(random, generationContext)`
        // (`NetherFossilStructure`).
        let mut wrng = crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
        let mut y = self.height.sample(&mut wrng, min_gen_y, gen_depth, sea_level);
        let column = ctx
            .chunk_generator
            .get_base_column(block_x, block_z, &ctx.height_accessor, rs);
        while y > sea_level {
            let current = column.get_block(y);
            y -= 1;
            let below = column.get_block(y);
            let below_is_soul_sand = below.block() == crate::structure::piece::block("minecraft:soul_sand");
            let below_is_sturdy = below.is_face_sturdy(1); // `Direction.UP` ordinal
            if current.is_air() && (below_is_soul_sand || below_is_sturdy) {
                break;
            }
        }
        if y <= sea_level {
            return None;
        }
        let position = BlockPos::new(block_x, y, block_z);
        Some(GenerationStub::deferred(position, move |builder| {
            add_pieces(ctx.templates, builder, random, position);
        }))
    }
}
