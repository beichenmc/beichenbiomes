//! `EndCityStructure`
//! (42 lines) and `EndCityPieces` (443 lines): the recursive tower/bridge
//! generator, plus the shulker/item-frame/chest data markers.

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use mc_nbt::{Compound, Tag};
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{Direction, PieceState, Rotation, StructurePiece};
use crate::structure::processor::{BlockIgnoreProcessor, Processor};
use crate::structure::structures::igloo::shared_template::{
    below, calculate_connected_position, TemplatePieceBase,
};
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, StructureBehavior, StructureLevel,
};

/// `MAX_GEN_DEPTH` (`EndCityPieces`).
const MAX_GEN_DEPTH: i32 = 8;
const END_CITY_TREASURE: &str = "minecraft:chests/end_city_treasure";

/// `TOWER_BRIDGES` (`EndCityPieces`).
const TOWER_BRIDGES: [(Rotation, BlockPos); 4] = [
    (Rotation::None, BlockPos::new(1, -1, 0)),
    (Rotation::Clockwise90, BlockPos::new(6, -1, 1)),
    (Rotation::CounterClockwise90, BlockPos::new(0, -1, 5)),
    (Rotation::Clockwise180, BlockPos::new(5, -1, 6)),
];
/// `FAT_TOWER_BRIDGES` (`EndCityPieces`).
const FAT_TOWER_BRIDGES: [(Rotation, BlockPos); 4] = [
    (Rotation::None, BlockPos::new(4, -1, 0)),
    (Rotation::Clockwise90, BlockPos::new(12, -1, 4)),
    (Rotation::CounterClockwise90, BlockPos::new(0, -1, 8)),
    (Rotation::Clockwise180, BlockPos::new(8, -1, 12)),
];

/// `EndCityPieces.EndCityPiece` (`EndCityPieces`).
#[derive(Clone)]
pub struct EndCityPiece {
    pub state: PieceState,
    pub base: TemplatePieceBase,
    /// `makeSettings(overwrite, rotation)`'s first processor choice
    /// (`EndCityPieces`).
    pub overwrite: bool,
}

impl EndCityPiece {
    /// `EndCityPiece(StructureTemplateManager, String, BlockPos, Rotation,
    /// boolean)` (`EndCityPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_name: &str,
        position: BlockPos,
        rotation: Rotation,
        overwrite: bool,
    ) -> Self {
        let template_location = format!("minecraft:end_city/{template_name}");
        let settings = make_settings(overwrite, rotation);
        let template = templates
            .get_or_create(&template_location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(&template, position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        // `StructurePiece` orientation is left at `None` for end city pieces
        // (`TemplateStructurePiece` defaults to NORTH; vanilla's
        // `EndCityPiece` never overrides it).
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(template_location, template, settings, position),
            overwrite,
        }
    }

    pub fn template_position(&self) -> BlockPos {
        self.base.template_position.get()
    }

    pub fn rotation(&self) -> Rotation {
        self.base.place_settings.borrow().rotation
    }

    /// `addPiece`'s `child.move(origin)` (`EndCityPieces`).
    pub fn move_by(&mut self, dx: i32, dy: i32, dz: i32) {
        self.base.move_piece(&mut self.state, dx, dy, dz);
    }

    /// `handleDataMarker` (`EndCityPieces`).
    fn handle_data_marker(
        marker_id: &str,
        position: BlockPos,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        rotation: Rotation,
        chunk_bb: &BoundingBox,
    ) {
        if marker_id.starts_with("Chest") {
            let chest_pos = below(position);
            // `if (chunkBB.isInside(chestPosition))` (`EndCityPieces`):
            // the chest below the marker is seeded only when the chest itself
            // is inside the chunk being generated, so a marker at the chunk's
            // bottom edge must not draw the loot seed.
            if chunk_bb.is_inside_pos(chest_pos) {
                let seed = random.next_long();
                level.set_loot_block_entity(chest_pos, END_CITY_TREASURE, seed);
            }
        } else if is_in_spawnable_bounds(position) {
            if marker_id.starts_with("Sentry") {
                // `SHULKER.create(level, STRUCTURE)`, `setPos`, `addFreshEntity`
                // (`EndCityPieces`): vanilla never calls
                // `finalizeSpawn` here (`EntityType.create` only runs the factory,
                // `WorldGenRegion.addFreshEntity` adds as is), so the sentry draws
                // nothing from the region random, carries no `random_spawn_bonus`
                // modifier and sets no persistence flag.
                level.add_fresh_entity(
                    "minecraft:shulker",
                    position.x as f64 + 0.5,
                    position.y as f64,
                    position.z as f64 + 0.5,
                    None,
                );
            } else if marker_id.starts_with("Elytra") {
                // `new ItemFrame(level, position, rotation.rotate(SOUTH))`
                // (`EndCityPieces`).
                let facing = rotation.rotate_direction(Direction::South);
                let mut nbt = Compound::new();
                nbt.insert("Facing", Tag::Byte(facing.get_3d_data_value() as i8));
                let mut item = Compound::new();
                item.insert("id", Tag::String("minecraft:elytra".to_string()));
                item.insert("count", Tag::Int(1));
                nbt.insert("Item", Tag::Compound(item));
                level.add_fresh_entity(
                    "minecraft:item_frame",
                    position.x as f64,
                    position.y as f64,
                    position.z as f64,
                    Some(&nbt),
                );
            }
        }
    }
}

/// `Level.isInSpawnableBounds` (`Level`).
fn is_in_spawnable_bounds(pos: BlockPos) -> bool {
    const MAX: i32 = 30_000_000;
    pos.y >= -20_000_000 && pos.y <= 20_000_000
        && pos.x >= -MAX
        && pos.z >= -MAX
        && pos.x < MAX
        && pos.z < MAX
}

/// `makeSettings` (`EndCityPieces`).
fn make_settings(overwrite: bool, rotation: Rotation) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings.ignore_entities = true;
    settings.rotation = rotation;
    let blocks = if overwrite {
        vec!["minecraft:structure_block".to_string()]
    } else {
        vec!["minecraft:structure_block".to_string(), "minecraft:air".to_string()]
    };
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor { blocks }));
    settings
}

/// `EndCityPieces.SectionGenerator` (`EndCityPieces`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SectionGenerator {
    HouseTower,
    Tower,
    TowerBridge,
    FatTower,
}

/// The per-generation mutable state of `TOWER_BRIDGE_GENERATOR.shipCreated`
/// (`EndCityPieces`); reset by `startHouseTower`.
struct GenState {
    ship_created: bool,
}

/// `addPiece` + `addHelper` (`EndCityPieces`): build a
/// child of `parent` at `offset`, move it into place via
/// `calculateConnectedPosition` and push it, returning its index.
#[allow(clippy::too_many_arguments)]
fn add_piece(
    templates: &StructureTemplateManager,
    pieces: &mut Vec<EndCityPiece>,
    parent: &EndCityPiece,
    offset: BlockPos,
    template_name: &str,
    rotation: Rotation,
    overwrite: bool,
) -> usize {
    let mut child = EndCityPiece::new(templates, template_name, parent.template_position(), rotation, overwrite);
    let origin = calculate_connected_position(
        &parent.base.place_settings.borrow(),
        offset,
        &child.base.place_settings.borrow(),
        BlockPos::ZERO,
    );
    child.move_by(origin.x, origin.y, origin.z);
    pieces.push(child);
    pieces.len() - 1
}

/// One `SectionGenerator.generate` (`EndCityPieces`): appends the
/// generated sub-pieces to `pieces` and reports success.
#[allow(clippy::too_many_arguments)]
fn generate_section(
    generator: SectionGenerator,
    gen_state: &mut GenState,
    templates: &StructureTemplateManager,
    gen_depth: i32,
    parent: &EndCityPiece,
    offset: BlockPos,
    pieces: &mut Vec<EndCityPiece>,
    random: &mut WorldgenRandom,
) -> bool {
    let rotation = parent.rotation();
    match generator {
        // `HOUSE_TOWER_GENERATOR.generate` (`EndCityPieces`).
        SectionGenerator::HouseTower => {
            if gen_depth > MAX_GEN_DEPTH {
                return false;
            }
            let mut last = add_piece(templates, pieces, parent, offset, "base_floor", rotation, true);
            let num_floors = random.next_int_bound(3);
            if num_floors == 0 {
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 4, -1), "base_roof", rotation, true);
                let _ = last;
            } else if num_floors == 1 {
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 0, -1), "second_floor_2", rotation, false);
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 8, -1), "second_roof", rotation, false);
                let p = pieces[last].clone();
                recursive_children(
                    SectionGenerator::Tower,
                    gen_state,
                    templates,
                    gen_depth + 1,
                    &p,
                    BlockPos::ZERO,
                    pieces,
                    random,
                );
            } else {
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 0, -1), "second_floor_2", rotation, false);
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 4, -1), "third_floor_2", rotation, false);
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(-1, 8, -1), "third_roof", rotation, true);
                let _ = last;
                let p = pieces[last].clone();
                recursive_children(
                    SectionGenerator::Tower,
                    gen_state,
                    templates,
                    gen_depth + 1,
                    &p,
                    BlockPos::ZERO,
                    pieces,
                    random,
                );
            }
            true
        }
        // `TOWER_GENERATOR.generate` (`EndCityPieces`).
        SectionGenerator::Tower => {
            let mut last = add_piece(
                templates,
                pieces,
                parent,
                BlockPos::new(3 + random.next_int_bound(2), -3, 3 + random.next_int_bound(2)),
                "tower_base",
                rotation,
                true,
            );
            let p = pieces[last].clone();
            last = add_piece(templates, pieces, &p, BlockPos::new(0, 7, 0), "tower_piece", rotation, true);
            let mut bridge_piece = if random.next_int_bound(3) == 0 { Some(last) } else { None };
            let tower_height = 1 + random.next_int_bound(3);
            for i in 0..tower_height {
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(0, 4, 0), "tower_piece", rotation, true);
                if i < tower_height - 1 && (random.next(1) != 0) {
                    bridge_piece = Some(last);
                }
            }
            if let Some(bridge_idx) = bridge_piece {
                for (bridge_rotation, bridge_offset) in TOWER_BRIDGES {
                    if random.next(1) != 0 {
                        let p = pieces[bridge_idx].clone();
                        let bridge_start = add_piece(
                            templates,
                            pieces,
                            &p,
                            bridge_offset,
                            "bridge_end",
                            rotation.get_rotated(bridge_rotation),
                            true,
                        );
                        let p = pieces[bridge_start].clone();
                        recursive_children(
                            SectionGenerator::TowerBridge,
                            gen_state,
                            templates,
                            gen_depth + 1,
                            &p,
                            BlockPos::ZERO,
                            pieces,
                            random,
                        );
                    }
                }
                let p = pieces[last].clone();
                add_piece(templates, pieces, &p, BlockPos::new(-1, 4, -1), "tower_top", rotation, true);
            } else if gen_depth != 7 {
                let p = pieces[last].clone();
                return recursive_children(
                    SectionGenerator::FatTower,
                    gen_state,
                    templates,
                    gen_depth + 1,
                    &p,
                    BlockPos::ZERO,
                    pieces,
                    random,
                );
            } else {
                let p = pieces[last].clone();
                add_piece(templates, pieces, &p, BlockPos::new(-1, 4, -1), "tower_top", rotation, true);
            }
            true
        }
        // `TOWER_BRIDGE_GENERATOR.generate` (`EndCityPieces`).
        SectionGenerator::TowerBridge => {
            let bridge_length = random.next_int_bound(4) + 1;
            let mut last = add_piece(templates, pieces, parent, BlockPos::new(0, 0, -4), "bridge_piece", rotation, true);
            pieces[last].set_gen_depth(-1);
            let mut next_y = 0;
            for _ in 0..bridge_length {
                if random.next(1) != 0 {
                    let p = pieces[last].clone();
                    last = add_piece(templates, pieces, &p, BlockPos::new(0, next_y, -4), "bridge_piece", rotation, true);
                    next_y = 0;
                } else {
                    if random.next(1) != 0 {
                        let p = pieces[last].clone();
                        last = add_piece(templates, pieces, &p, BlockPos::new(0, next_y, -4), "bridge_steep_stairs", rotation, true);
                    } else {
                        let p = pieces[last].clone();
                        last = add_piece(templates, pieces, &p, BlockPos::new(0, next_y, -8), "bridge_gentle_stairs", rotation, true);
                    }
                    next_y = 4;
                }
            }
            if !gen_state.ship_created && random.next_int_bound(10 - gen_depth) == 0 {
                let p = pieces[last].clone();
                add_piece(
                    templates,
                    pieces,
                    &p,
                    BlockPos::new(-8 + random.next_int_bound(8), next_y, -70 + random.next_int_bound(10)),
                    "ship",
                    rotation,
                    true,
                );
                gen_state.ship_created = true;
            } else {
                let p = pieces[last].clone();
                if !recursive_children(
                    SectionGenerator::HouseTower,
                    gen_state,
                    templates,
                    gen_depth + 1,
                    &p,
                    BlockPos::new(-3, next_y + 1, -11),
                    pieces,
                    random,
                ) {
                    return false;
                }
            }
            let p = pieces[last].clone();
            let bridge_end = add_piece(
                templates,
                pieces,
                &p,
                BlockPos::new(4, next_y, 0),
                "bridge_end",
                rotation.get_rotated(Rotation::Clockwise180),
                true,
            );
            pieces[bridge_end].set_gen_depth(-1);
            true
        }
        // `FAT_TOWER_GENERATOR.generate` (`EndCityPieces`).
        SectionGenerator::FatTower => {
            let mut last = add_piece(templates, pieces, parent, BlockPos::new(-3, 4, -3), "fat_tower_base", rotation, true);
            let p = pieces[last].clone();
            last = add_piece(templates, pieces, &p, BlockPos::new(0, 4, 0), "fat_tower_middle", rotation, true);
            let mut i = 0;
            while i < 2 && random.next_int_bound(3) != 0 {
                let p = pieces[last].clone();
                last = add_piece(templates, pieces, &p, BlockPos::new(0, 8, 0), "fat_tower_middle", rotation, true);
                for (bridge_rotation, bridge_offset) in FAT_TOWER_BRIDGES {
                    if random.next(1) != 0 {
                        let p = pieces[last].clone();
                        let bridge_start = add_piece(
                            templates,
                            pieces,
                            &p,
                            bridge_offset,
                            "bridge_end",
                            rotation.get_rotated(bridge_rotation),
                            true,
                        );
                        let p = pieces[bridge_start].clone();
                        recursive_children(
                            SectionGenerator::TowerBridge,
                            gen_state,
                            templates,
                            gen_depth + 1,
                            &p,
                            BlockPos::ZERO,
                            pieces,
                            random,
                        );
                    }
                }
                i += 1;
            }
            let p = pieces[last].clone();
            add_piece(templates, pieces, &p, BlockPos::new(-2, 8, -2), "fat_tower_top", rotation, true);
            true
        }
    }
}

/// `recursiveChildren` (`EndCityPieces`): generate into a fresh
/// list, stamp a shared gen-depth tag, drop the list on collision with pieces
/// of a different depth, else commit.
#[allow(clippy::too_many_arguments)]
fn recursive_children(
    generator: SectionGenerator,
    gen_state: &mut GenState,
    templates: &StructureTemplateManager,
    gen_depth: i32,
    parent: &EndCityPiece,
    offset: BlockPos,
    pieces: &mut Vec<EndCityPiece>,
    random: &mut WorldgenRandom,
) -> bool {
    if gen_depth > MAX_GEN_DEPTH {
        return false;
    }
    let mut child_pieces: Vec<EndCityPiece> = Vec::new();
    if generate_section(generator, gen_state, templates, gen_depth, parent, offset, &mut child_pieces, random) {
        let child_tag = random.next_int();
        for child in &mut child_pieces {
            child.set_gen_depth(child_tag);
        }
        let mut collision = false;
        for child in &child_pieces {
            if let Some(idx) = crate::structure::piece::find_collision_piece(
                pieces.iter().map(|p| p.get_bounding_box()),
                child.get_bounding_box(),
            ) {
                if pieces[idx].get_gen_depth() != parent.get_gen_depth() {
                    collision = true;
                    break;
                }
            }
        }
        if !collision {
            pieces.extend(child_pieces);
            return true;
        }
    }
    false
}

impl StructurePiece for EndCityPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.END_CITY_PIECE`.
    fn get_type_name(&self) -> &'static str {
        "ECP"
    }

    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        _generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        let rotation = self.base.place_settings.borrow().rotation;
        self.base.post_process_template(
            &self.state,
            level,
            random,
            chunk_bb,
            reference_pos,
            move |marker, position, level, random, chunk_bb| {
                EndCityPiece::handle_data_marker(marker, position, level, random, rotation, chunk_bb)
            },
        );
    }
}

/// `startHouseTower` (`EndCityPieces`).
pub fn start_house_tower(
    templates: &StructureTemplateManager,
    origin: BlockPos,
    rotation: Rotation,
    pieces: &mut Vec<EndCityPiece>,
    random: &mut WorldgenRandom,
) {
    // The four `init()` calls (`EndCityPieces`) only reset
    // `TOWER_BRIDGE_GENERATOR.shipCreated`; fresh state does that here.
    let mut gen_state = GenState { ship_created: false };
    let mut last = {
        let p = EndCityPiece::new(templates, "base_floor", origin, rotation, true);
        pieces.push(p);
        pieces.len() - 1
    };
    let p = pieces[last].clone();
    last = add_piece(templates, pieces, &p, BlockPos::new(-1, 0, -1), "second_floor_1", rotation, false);
    let p = pieces[last].clone();
    last = add_piece(templates, pieces, &p, BlockPos::new(-1, 4, -1), "third_floor_1", rotation, false);
    let p = pieces[last].clone();
    last = add_piece(templates, pieces, &p, BlockPos::new(-1, 8, -1), "third_roof", rotation, true);
    let p = pieces[last].clone();
    recursive_children(
        SectionGenerator::Tower,
        &mut gen_state,
        templates,
        1,
        &p,
        BlockPos::ZERO,
        pieces,
        random,
    );
}

/// `EndCityStructure` (`EndCityStructure`).
pub struct EndCityStructure;

impl EndCityStructure {
    pub fn from_json(_v: &Value) -> Result<Self, String> {
        Ok(Self)
    }
}

impl StructureBehavior for EndCityStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:end_city"
    }

    /// `EndCityStructure.findGenerationPoint` (`EndCityStructure`):
    /// random rotation, 5x5 box offset 7 blocks, start Y at least 60.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
        // `getLowestYIn5by5BoxOffset7Blocks` (`Structure`).
        let (offset_x, offset_z) = match rotation {
            Rotation::Clockwise90 => (-5, 5),
            Rotation::Clockwise180 => (-5, -5),
            Rotation::CounterClockwise90 => (5, -5),
            Rotation::None => (5, 5),
        };
        let block_x = (ctx.chunk_pos.x << 4) + 7;
        let block_z = (ctx.chunk_pos.z << 4) + 7;
        let start_y = ctx.lowest_y(block_x, block_z, offset_x, offset_z, rs);
        let start_pos = BlockPos::new(block_x, start_y, block_z);
        if start_pos.y < 60 {
            return None;
        }
        Some(GenerationStub::deferred(start_pos, move |builder| {
            let mut pieces: Vec<EndCityPiece> = Vec::new();
            start_house_tower(ctx.templates, start_pos, rotation, &mut pieces, random);
            for piece in pieces {
                builder.add_piece(Box::new(piece));
            }
        }))
    }
}

#[cfg(test)]
mod elytra_marker_tests {
    use super::*;
    use std::cell::RefCell;

    /// Records the entities a data marker spawns.
    struct Recorder {
        entities: RefCell<Vec<(String, Compound)>>,
        random: mc_random::RandomSource,
    }

    impl crate::structure::world::StructureLevel for Recorder {
        fn block_state(&self, _pos: BlockPos) -> mc_data::block::BlockState {
            mc_data::block::BlockState::AIR
        }
        fn biome_at(&self, _pos: BlockPos) -> u16 {
            0
        }
        fn set_block_state(&mut self, _pos: BlockPos, _state: mc_data::block::BlockState) {}
        fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
            true
        }
        fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
        fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
        fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
            63
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height_span(&self) -> i32 {
            384
        }
        fn block_entity(&self, _pos: BlockPos) -> Option<Compound> {
            None
        }
        fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
            None
        }
        fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
        fn add_fresh_entity(
            &mut self,
            ty: &str,
            _x: f64,
            _y: f64,
            _z: f64,
            nbt: Option<&Compound>,
        ) {
            self.entities
                .borrow_mut()
                .push((ty.to_string(), nbt.cloned().unwrap_or_default()));
        }
        fn seed(&self) -> i64 {
            1
        }
        fn random(&mut self) -> &mut mc_random::RandomSource {
            &mut self.random
        }
    }

    /// `EndCityPieces.EndCityPiece.handleDataMarker` (`EndCityPieces`):
    /// an `Elytra` marker spawns an `ItemFrame` that already holds one elytra,
    /// facing `rotation.rotate(SOUTH)`. The frame is a plain entity, not a mob,
    /// so `Mob.checkDespawn` never touches it.
    #[test]
    fn the_elytra_marker_spawns_a_frame_holding_an_elytra() {
        use std::cell::RefCell as _R;
        let mut level = Recorder {
            entities: _R::new(Vec::new()),
            random: mc_random::RandomSource::create(1),
        };
        let bbox = BoundingBox::new(0, 0, 0, 16, 16, 16);
        let pos = BlockPos::new(8, 4, 8);
        let mut rng = WorldgenRandom::new(mc_random::RandomSource::create(7));
        EndCityPieceMarkerShim::handle(
            "Elytra",
            pos,
            &mut level,
            &mut rng,
            Rotation::Clockwise90,
            &bbox,
        );
        let entities = level.entities.borrow();
        assert_eq!(entities.len(), 1, "one entity from the Elytra marker");
        let (ty, nbt) = &entities[0];
        assert_eq!(ty, "minecraft:item_frame");
        let item = nbt.get_compound("Item").expect("the frame holds an item");
        assert_eq!(item.get_str("id"), Some("minecraft:elytra"), "an elytra");
        let facing = nbt.get_byte("Facing").map(i32::from);
        assert_eq!(
            facing,
            Some(Rotation::Clockwise90.rotate_direction(Direction::South).get_3d_data_value()),
            "the frame faces rotation.rotate(SOUTH)"
        );
    }

    /// The marker entry point is private; this shim exposes exactly the branch
    /// under test (`handle_data_marker`'s Elytra arm).
    struct EndCityPieceMarkerShim;
    impl EndCityPieceMarkerShim {
        fn handle(
            marker_id: &str,
            position: BlockPos,
            level: &mut dyn crate::structure::world::StructureLevel,
            random: &mut WorldgenRandom,
            rotation: Rotation,
            chunk_bb: &BoundingBox,
        ) {
            EndCityPiece::handle_data_marker(
                marker_id, position, level, random, rotation, chunk_bb,
            );
        }
    }

    /// `EndCityPieces`: the frame is `new ItemFrame(level, pos, dir)` with `setItem` — never made
    /// invisible (`ItemFrame`).
    #[test]
    fn the_elytra_frame_is_visible() {
        let mut level = crate::structure::test_support::TestLevel::new(1);
        let mut rng = WorldgenRandom::new(mc_random::RandomSource::create(7));
        EndCityPieceMarkerShim::handle(
            "Elytra",
            BlockPos::new(8, 4, 8),
            &mut level,
            &mut rng,
            Rotation::None,
            &BoundingBox::new(0, 0, 0, 16, 16, 16),
        );
        let nbt = level.entities[0].4.as_ref().unwrap();
        assert_ne!(nbt.get_byte("Invisible"), Some(1), "no Invisible flag");
    }

    /// `EndCityPieces`: the sentry is `SHULKER.create(level, STRUCTURE)`, `setPos`, `addFreshEntity` —
    /// vanilla never calls `finalizeSpawn` there, so no region draw, no `random_spawn_bonus` modifier, no flag.
    #[test]
    fn the_sentry_shulker_is_not_finalized() {
        let mut level = crate::structure::test_support::TestLevel::new(5);
        let mut rng = WorldgenRandom::new(mc_random::RandomSource::create(7));
        EndCityPieceMarkerShim::handle(
            "Sentry",
            BlockPos::new(8, 4, 8),
            &mut level,
            &mut rng,
            Rotation::None,
            &BoundingBox::new(0, 0, 0, 16, 16, 16),
        );
        assert_eq!(level.entities.len(), 1);
        let (ty, x, y, z, nbt) = &level.entities[0];
        assert_eq!(ty, "minecraft:shulker");
        assert_eq!((*x, *y, *z), (8.5, 4.0, 8.5));
        assert!(nbt.as_ref().map_or(true, |n| n.get_list("attributes").is_none() && n.get_bool("LeftHanded").is_none()));
        let mut reference = mc_random::RandomSource::create(5);
        assert_eq!(level.random.next_int(), reference.next_int(), "the region random is untouched");
    }
}
