//! `ShipwreckStructure`
//! (56 lines) and `ShipwreckPieces` (190 lines): a template shipwreck,
//! optionally beached on `WORLD_SURFACE_WG` instead of the ocean floor.

use std::cell::Cell;

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{Direction, Mirror, PieceState, Rotation, StructurePiece};
use crate::structure::processor::{BlockIgnoreProcessor, Processor};
use crate::structure::structures::igloo::shared_template::{below, TemplatePieceBase};
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::{
    on_top_of_chunk_center, BoundingBox, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel,
};

/// `ShipwreckPieces.NUMBER_OF_BLOCKS_ALLOWED_IN_WORLD_GEN_REGION`
/// (`ShipwreckPieces`).
const MAX_SIZE: i32 = 32;
/// `ShipwreckPieces.PIVOT` (`ShipwreckPieces`).
const PIVOT: BlockPos = BlockPos::new(4, 0, 15);

/// `STRUCTURE_LOCATION_BEACHED` (`ShipwreckPieces`).
const LOCATION_BEACHED: [&str; 11] = [
    "minecraft:shipwreck/with_mast",
    "minecraft:shipwreck/sideways_full",
    "minecraft:shipwreck/sideways_fronthalf",
    "minecraft:shipwreck/sideways_backhalf",
    "minecraft:shipwreck/rightsideup_full",
    "minecraft:shipwreck/rightsideup_fronthalf",
    "minecraft:shipwreck/rightsideup_backhalf",
    "minecraft:shipwreck/with_mast_degraded",
    "minecraft:shipwreck/rightsideup_full_degraded",
    "minecraft:shipwreck/rightsideup_fronthalf_degraded",
    "minecraft:shipwreck/rightsideup_backhalf_degraded",
];

/// `STRUCTURE_LOCATION_OCEAN` (`ShipwreckPieces`).
const LOCATION_OCEAN: [&str; 20] = [
    "minecraft:shipwreck/with_mast",
    "minecraft:shipwreck/upsidedown_full",
    "minecraft:shipwreck/upsidedown_fronthalf",
    "minecraft:shipwreck/upsidedown_backhalf",
    "minecraft:shipwreck/sideways_full",
    "minecraft:shipwreck/sideways_fronthalf",
    "minecraft:shipwreck/sideways_backhalf",
    "minecraft:shipwreck/rightsideup_full",
    "minecraft:shipwreck/rightsideup_fronthalf",
    "minecraft:shipwreck/rightsideup_backhalf",
    "minecraft:shipwreck/with_mast_degraded",
    "minecraft:shipwreck/upsidedown_full_degraded",
    "minecraft:shipwreck/upsidedown_fronthalf_degraded",
    "minecraft:shipwreck/upsidedown_backhalf_degraded",
    "minecraft:shipwreck/sideways_full_degraded",
    "minecraft:shipwreck/sideways_fronthalf_degraded",
    "minecraft:shipwreck/sideways_backhalf_degraded",
    "minecraft:shipwreck/rightsideup_full_degraded",
    "minecraft:shipwreck/rightsideup_fronthalf_degraded",
    "minecraft:shipwreck/rightsideup_backhalf_degraded",
];

/// `MARKERS_TO_LOOT` (`ShipwreckPieces`).
fn marker_loot(marker_id: &str) -> Option<&'static str> {
    match marker_id {
        "map_chest" => Some("minecraft:chests/shipwreck_map"),
        "treasure_chest" => Some("minecraft:chests/shipwreck_treasure"),
        "supply_chest" => Some("minecraft:chests/shipwreck_supply"),
        _ => None,
    }
}

/// `ShipwreckPieces.ShipwreckPiece` (`ShipwreckPieces`).
pub struct ShipwreckPiece {
    state: PieceState,
    base: TemplatePieceBase,
    /// `isBeached` (`ShipwreckPieces`).
    is_beached: bool,
    /// `heightAdjusted` (`ShipwreckPieces`).
    height_adjusted: Cell<bool>,
}

impl ShipwreckPiece {
    /// `ShipwreckPiece(...)` ctor (`ShipwreckPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_location: &str,
        position: BlockPos,
        rotation: Rotation,
        is_beached: bool,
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
            is_beached,
            height_adjusted: Cell::new(false),
        }
    }

    /// `makeSettings` (`ShipwreckPieces`):
    /// `STRUCTURE_AND_AIR` ignore, pivot `(4, 0, 15)`.
    pub fn layout_settings(rotation: Rotation) -> StructurePlaceSettings {
        make_settings(rotation)
    }

    /// `isTooBigToFitInWorldGenRegion` (`ShipwreckPieces`).
    pub fn is_too_big_to_fit_in_world_gen_region(&self) -> bool {
        let (sx, sy, _) = self.base.template.size();
        sx > MAX_SIZE || sy > MAX_SIZE
    }

    /// `calculateBeachedPosition` (`ShipwreckPieces`).
    pub fn calculate_beached_position(&self, min_y: i32, random: &mut WorldgenRandom) -> i32 {
        min_y - self.base.template.size().1 / 2 - random.next_int_bound(3)
    }

    /// `adjustPositionHeight` (`ShipwreckPieces`).
    pub fn adjust_position_height(&mut self, new_height: i32) {
        self.height_adjusted.set(true);
        let p = self.base.template_position.get();
        self.base.template_position.set(BlockPos::new(p.x, new_height, p.z));
    }

    /// `handleDataMarker` (`ShipwreckPieces`).
    fn handle_data_marker(
        marker_id: &str,
        position: BlockPos,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        _chunk_bb: &BoundingBox,
    ) {
        if let Some(loot) = marker_loot(marker_id) {
            // `RandomizableContainer.setBlockEntityLootTable(level, random,
            // position.below(), lootTable)` (`ShipwreckPieces`).
            let seed = random.next_long();
            level.set_loot_block_entity(below(position), loot, seed);
        }
    }
}

/// `makeSettings` free fn (`ShipwreckPieces`).
fn make_settings(rotation: Rotation) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.mirror = Mirror::None;
    settings.set_rotation_pivot(PIVOT);
    // `BlockIgnoreProcessor.STRUCTURE_AND_AIR` (`BlockIgnoreProcessor`).
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor {
        blocks: vec!["minecraft:structure_block".to_string(), "minecraft:air".to_string()],
    }));
    settings
}

/// `ShipwreckPieces.addRandomPiece` (`ShipwreckPieces`): pick a
/// random template; the caller adds the piece after the height adjustment
/// (`adjustPositionHeight` does not touch the bounding box, so building first
/// and adding after is observationally identical to vanilla's add-then-adjust).
pub fn build_random_piece(
    templates: &StructureTemplateManager,
    position: BlockPos,
    rotation: Rotation,
    random: &mut WorldgenRandom,
    is_beached: bool,
) -> ShipwreckPiece {
    let locations = if is_beached { &LOCATION_BEACHED[..] } else { &LOCATION_OCEAN[..] };
    let template_location = locations[random.next_int_bound(locations.len() as i32) as usize];
    ShipwreckPiece::new(templates, template_location, position, rotation, is_beached)
}

impl StructurePiece for ShipwreckPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.SHIPWRECK_PIECE`.
    fn get_type_name(&self) -> &'static str {
        "Ship"
    }

    /// `ShipwreckPiece.postProcess` (`ShipwreckPieces`): heightmap
    /// snap (mean for ocean floor, `min - height/2 - rand` when beached).
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        let heightmap_type = if self.is_beached {
            HeightmapType::WorldSurfaceWg
        } else {
            HeightmapType::OceanFloorWg
        };
        if !self.height_adjusted.get() && !self.is_too_big_to_fit_in_world_gen_region() {
            let mut min_y = level.min_y() + level.height_span();
            let (size_x, _, size_z) = self.base.template.size();
            let position = self.base.template_position.get();
            let base_size = size_x * size_z;
            let target = if base_size == 0 {
                level.height(heightmap_type, position.x, position.z)
            } else {
                let mut mean = 0;
                for dz in 0..size_z {
                    for dx in 0..size_x {
                        let h = level.height(heightmap_type, position.x + dx, position.z + dz);
                        mean += h;
                        min_y = min_y.min(h);
                    }
                }
                mean / base_size
            };
            let new_y = if self.is_beached {
                min_y - self.base.template.size().1 / 2 - random.next_int_bound(3)
            } else {
                target
            };
            self.base.template_position.set(BlockPos::new(position.x, new_y, position.z));
            self.height_adjusted.set(true);
        }
        self.base.post_process_template(
            &self.state,
            level,
            random,
            chunk_bb,
            reference_pos,
            Self::handle_data_marker,
        );
    }
}

/// `ShipwreckStructure` (`ShipwreckStructure`).
pub struct ShipwreckStructure {
    /// `isBeached` (`ShipwreckStructure`).
    pub is_beached: bool,
}

impl ShipwreckStructure {
    /// `RecordCodecBuilder` with `is_beached` (`ShipwreckStructure`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let is_beached = v
            .get("is_beached")
            .and_then(Value::as_bool)
            .ok_or("shipwreck without `is_beached`")?;
        Ok(Self { is_beached })
    }
}

impl StructureBehavior for ShipwreckStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:shipwreck"
    }

    /// `ShipwreckStructure.findGenerationPoint`
    /// (`ShipwreckStructure`): heightmap depends on `is_beached`.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let ty = if self.is_beached {
            HeightmapType::WorldSurfaceWg
        } else {
            HeightmapType::OceanFloorWg
        };
        on_top_of_chunk_center(ctx, ty, rs, move |builder, rs| {
            let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
            let offset_pos = BlockPos::new(ctx.chunk_pos.x << 4, 90, ctx.chunk_pos.z << 4);
            let mut piece = build_random_piece(ctx.templates, offset_pos, rotation, random, self.is_beached);
            if piece.is_too_big_to_fit_in_world_gen_region() {
                let bb = *piece.get_bounding_box();
                let height = if self.is_beached {
                    let min_y = ctx.lowest_y(bb.min_x, bb.min_z, bb.x_span(), bb.z_span(), rs);
                    piece.calculate_beached_position(min_y, random)
                } else {
                    ctx.mean_first_occupied_height(bb.min_x, bb.x_span(), bb.min_z, bb.z_span(), rs)
                };
                piece.adjust_position_height(height);
            }
            builder.add_piece(Box::new(piece));
        })
    }
}
