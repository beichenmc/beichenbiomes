//! `StructureTemplate.placeInWorld` keeps every palette property — the
//! `desert_tannery_1` jungle doors are the regression fixture: palette entries
//! 15/17 carry `jungle_door[open=true,facing=west,hinge=left,...]`
//! (`crates/worldgen/assets/structure/village/desert/houses/desert_tannery_1.nbt`),
//! and neither `rotate_state` nor `mirror_state` touches `open`
//! (`DoorBlock.rotate`/`DoorBlock.mirror` rewrite `FACING`/`HINGE` only,
//! `DoorBlock`), so the cell must come out of the write path with
//! `open=true` at every rotation.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::Compound;
use mc_worldgen::feature::{HeightmapType, PosExt};
use mc_worldgen::structure::piece::Rotation;
use mc_worldgen::structure::template::{StructurePlaceSettings, StructureTemplate};
use mc_worldgen::structure::StructureLevel;

/// A flat block map: enough of `StructureLevel` for `placeInWorld` with
/// `knownShape` (no shape pass, no block entities, no entities).
struct FlatLevel {
    blocks: std::collections::HashMap<(i32, i32, i32), BlockState>,
}

impl StructureLevel for FlatLevel {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        *self
            .blocks
            .get(&(pos.x, pos.y, pos.z))
            .unwrap_or(&BlockState::AIR)
    }
    fn biome_at(&self, _pos: BlockPos) -> u16 {
        0
    }
    fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
        self.blocks.insert((pos.x, pos.y, pos.z), state);
    }
    fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
        true
    }
    fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
    fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
    fn height(&self, _ty: HeightmapType, _x: i32, _z: i32) -> i32 {
        64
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
    fn add_fresh_entity(&mut self, _ty: &str, _x: f64, _y: f64, _z: f64, _nbt: Option<&Compound>) {}
    fn seed(&self) -> i64 {
        0
    }
    fn random(&mut self) -> &mut mc_random::RandomSource {
        unreachable!("template placement reads no level random")
    }
}

fn place(rotation: Rotation) -> FlatLevel {
    let template = StructureTemplate::load("minecraft:village/desert/houses/desert_tannery_1")
        .expect("tannery template");
    let mut level = FlatLevel {
        blocks: std::collections::HashMap::new(),
    };
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.ignore_entities = true;
    settings.known_shape = true;
    let mut random = mc_random::RandomSource::create(7);
    let position = BlockPos::new(0, 64, 0);
    assert!(template.place_in_world(
        &mut level,
        position,
        position,
        &mut settings,
        &mut random,
        18,
    ));
    level
}

/// Every door the `desert_tannery_1` palette holds lands with `open` exactly as
/// the palette declares it, under all four rotations.
#[test]
fn tannery_doors_keep_their_open_property_through_placement() {
    let template = StructureTemplate::load("minecraft:village/desert/houses/desert_tannery_1")
        .expect("tannery template");
    let doors: Vec<_> = template.palettes[0]
        .blocks()
        .iter()
        .filter(|b| b.state.block().name().ends_with("_door"))
        .collect();
    assert_eq!(doors.len(), 10, "the tannery ships five doors (two halves each)");
    let open_count = doors
        .iter()
        .filter(|b| b.state.property("open") == Some("true"))
        .count();
    assert_eq!(
        open_count, 2,
        "palette entries 15/17 carry open=true (lower + upper half)"
    );

    for rotation in [
        Rotation::None,
        Rotation::Clockwise90,
        Rotation::Clockwise180,
        Rotation::CounterClockwise90,
    ] {
        let level = place(rotation);
        let mut open_cells = 0;
        for block_info in template.palettes[0].blocks() {
            if !block_info.state.block().name().ends_with("_door") {
                continue;
            }
            let pos = StructureTemplate::calculate_relative_position(
                &StructurePlaceSettings {
                    rotation,
                    ..Default::default()
                },
                block_info.pos,
            )
            .offset(0, 64, 0);
            let placed = level.block_state(pos);
            assert_eq!(
                placed.property("open"),
                block_info.state.property("open"),
                "rotation {rotation:?}: {pos:?} lost its `open` value \
                 (placed {placed:?}, palette {:?})",
                block_info.state.properties(),
            );
            if placed.property("open") == Some("true") {
                open_cells += 1;
            }
        }
        assert_eq!(
            open_cells, 2,
            "rotation {rotation:?}: both halves of the open door stay open"
        );
    }
}
