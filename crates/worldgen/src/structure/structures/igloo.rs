//! `IglooStructure`
//! (38 lines) and `IglooPieces` (154 lines): a template piece whose
//! `postProcess` snaps the igloo top to `WORLD_SURFACE_WG`.

// Shared `TemplateStructurePiece` support for the small-structure ports
// (igloo, shipwreck, ruined portal, ocean ruin, nether fossil, end city);
// declared here per the work assignment (submodules live inside owned files).
#[path = "shared_template.rs"]
pub(crate) mod shared_template;
// Shared `ScatteredFeaturePiece` support (desert pyramid, jungle temple,
// swamp hut); declared here next to `shared_template` so its module path is
// stable for the whole small-structure group.
#[path = "shared_scattered.rs"]
pub(crate) mod shared_scattered;
use mc_data::block::BlockState;
use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{Direction, Mirror, PieceState, Rotation, StructurePiece};
use crate::structure::pool::LiquidSettings;
use crate::structure::processor::{BlockIgnoreProcessor, Processor};
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::structures::igloo::shared_template::{
    below, calculate_relative_position, offset, TemplatePieceBase,
};

use crate::structure::{
    on_top_of_chunk_center, BoundingBox, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel,
};

/// `IglooPieces.GENERATION_HEIGHT` (`IglooPieces`).
pub const GENERATION_HEIGHT: i32 = 90;
/// `STRUCTURE_LOCATION_IGLOO` (`IglooPieces`).
const STRUCTURE_LOCATION_IGLOO: &str = "minecraft:igloo/top";
/// `STRUCTURE_LOCATION_LADDER` (`IglooPieces`).
const STRUCTURE_LOCATION_LADDER: &str = "minecraft:igloo/middle";
/// `STRUCTURE_LOCATION_LABORATORY` (`IglooPieces`).
const STRUCTURE_LOCATION_LABORATORY: &str = "minecraft:igloo/bottom";
/// `BuiltInLootTables.IGLOO_CHEST`.
const IGLOO_CHEST: &str = "minecraft:chests/igloo_chest";

/// `IglooPieces.PIVOTS` (`IglooPieces`).
fn pivot_for(template_location: &str) -> BlockPos {
    match template_location {
        STRUCTURE_LOCATION_IGLOO => BlockPos::new(3, 5, 5),
        STRUCTURE_LOCATION_LADDER => BlockPos::new(1, 3, 1),
        _ => BlockPos::new(3, 6, 7),
    }
}

/// `IglooPieces.OFFSETS` (`IglooPieces`).
fn template_offset(template_location: &str) -> BlockPos {
    match template_location {
        STRUCTURE_LOCATION_IGLOO => BlockPos::ZERO,
        STRUCTURE_LOCATION_LADDER => BlockPos::new(2, -3, 4),
        _ => BlockPos::new(0, -3, -2),
    }
}

/// `IglooPieces.addPieces` (`IglooPieces`): 50% chance of a
/// `depth`-long ladder down to the laboratory, plus the igloo top.
pub fn add_pieces(
    templates: &StructureTemplateManager,
    position: BlockPos,
    rotation: Rotation,
    accessor: &mut dyn crate::structure::piece::StructurePieceAccessor,
    random: &mut WorldgenRandom,
) {
    if random.next_double() < 0.5 {
        let depth = random.next_int_bound(8) + 4;
        accessor.add_piece(Box::new(IglooPiece::new(
            templates,
            STRUCTURE_LOCATION_LABORATORY,
            position,
            rotation,
            depth * 3,
        )));
        for i in 0..depth - 1 {
            accessor.add_piece(Box::new(IglooPiece::new(
                templates,
                STRUCTURE_LOCATION_LADDER,
                position,
                rotation,
                i * 3,
            )));
        }
    }
    accessor.add_piece(Box::new(IglooPiece::new(
        templates,
        STRUCTURE_LOCATION_IGLOO,
        position,
        rotation,
        0,
    )));
}

/// `IglooPiece` (`IglooPieces`).
pub struct IglooPiece {
    state: PieceState,
    base: TemplatePieceBase,
}

impl IglooPiece {
    /// `IglooPiece(...)` ctor (`IglooPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_location: &str,
        position: BlockPos,
        rotation: Rotation,
        depth: i32,
    ) -> Self {
        let settings = make_settings(rotation, template_location);
        let template_position = make_position(template_location, position, depth);
        let template = templates
            .get_or_create(template_location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = template.get_bounding_box(template_position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        // `TemplateStructurePiece` ctor `setOrientation(Direction.NORTH)`
        // (`TemplateStructurePiece`).
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(template_location.to_string(), template, settings, template_position),
        }
    }


    /// `handleDataMarker` (`IglooPieces`): `"chest"` clears the
    /// marker block and seeds the chest below it.
    fn handle_data_marker(
        marker_id: &str,
        position: BlockPos,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        _chunk_bb: &BoundingBox,
    ) {
        if marker_id == "chest" {
            level.set_block_state(position, BlockState::AIR);
            // `ChestBlockEntity.setLootTable` on the block below
            // (`IglooPieces`); stored as loot-table + seed.
            if level.block_entity(below(position)).is_some() {
                let seed = random.next_long();
                level.set_loot_block_entity(below(position), IGLOO_CHEST, seed);
            }
        }
    }
}

/// `makeSettings` free fn (`IglooPieces`).
fn make_settings(rotation: Rotation, template_location: &str) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.mirror = Mirror::None;
    settings.set_rotation_pivot(pivot_for(template_location));
    // `BlockIgnoreProcessor.STRUCTURE_BLOCK` (`BlockIgnoreProcessor`)
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor {
        blocks: vec!["minecraft:structure_block".to_string()],
    }));
    // `setLiquidSettings(LiquidSettings.IGNORE_WATERLOGGING)`
    // (`IglooPieces`); field lands with the template port.
    settings.liquid_settings = LiquidSettings::IgnoreWaterlogging;
    settings
}

/// `makePosition` free fn (`IglooPieces`).
fn make_position(template_location: &str, position: BlockPos, depth: i32) -> BlockPos {
    let o = template_offset(template_location);
    // `position.offset(OFFSETS.get(location)).below(depth)`
    // (`IglooPieces`).
    offset(offset(position, o.x, o.y, o.z), 0, -depth, 0)
}

impl StructurePiece for IglooPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.IGLOO`.
    fn get_type_name(&self) -> &'static str {
        "Iglu"
    }

    /// `IglooPiece.postProcess` (`IglooPieces`): move the template
    /// down to the world's surface, place it, seal the trapdoor hole, restore.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        // `Identifier.parse(this.templateName)` (`IglooPieces`):
        // `templateName` is `templateLocation.toString()`, i.e. the asset id.
        let template_location = self.base.template_name.clone();
        let settings = make_settings(self.base.place_settings.borrow().rotation, &template_location);
        let offset_v = template_offset(&template_location);
        // `calculateRelativePosition(settings, new BlockPos(3 - offset.getX(), 0, -offset.getZ()))`
        // (`IglooPieces`).
        let rel = calculate_relative_position(
            &settings,
            BlockPos::new(3 - offset_v.x, 0, -offset_v.z),
        );
        let entrance_pos = offset(self.base.template_position.get(), rel.x, rel.y, rel.z);
        let height = level.height(HeightmapType::WorldSurfaceWg, entrance_pos.x, entrance_pos.z);
        let old_template_pos = self.base.template_position.get();
        self.base.template_position.set(BlockPos::new(
            old_template_pos.x,
            old_template_pos.y + height - GENERATION_HEIGHT - 1,
            old_template_pos.z,
        ));
        self.base.post_process_template(
            &self.state,
            level,
            random,
            chunk_bb,
            reference_pos,
            Self::handle_data_marker,
        );
        if template_location == STRUCTURE_LOCATION_IGLOO {
            let rel = calculate_relative_position(&settings, BlockPos::new(3, 0, 5));
            let trapdoor_pos = offset(self.base.template_position.get(), rel.x, rel.y, rel.z);
            let below_state = level.block_state(below(trapdoor_pos));
            if !below_state.is_air() && below_state.block() != block("minecraft:ladder") {
                level.set_block_state(trapdoor_pos, block("minecraft:snow_block").default_state());
            }
        }
        self.base.template_position.set(old_template_pos);
    }
}

/// `IglooStructure` (`IglooStructure`).
pub struct IglooStructure;

impl IglooStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for IglooStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:igloo"
    }

    /// `IglooStructure.findGenerationPoint` (`IglooStructure`):
    /// `onTopOfChunkCenter(WORLD_SURFACE_WG)` at the chunk's min corner,
    /// `Rotation.getRandom`, then `IglooPieces.addPieces`.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        on_top_of_chunk_center(ctx, HeightmapType::WorldSurfaceWg, rs, move |builder, _rs| {
            let start_pos = BlockPos::new(
                ctx.chunk_pos.x << 4,
                GENERATION_HEIGHT,
                ctx.chunk_pos.z << 4,
            );
            // `Rotation.getRandom` (`Rotation`) = `Util.getRandom`.
            let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
            add_pieces(ctx.templates, start_pos, rotation, builder, random);
        })
    }
}
