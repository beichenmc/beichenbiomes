//! Shared support for the `TemplateStructurePiece` subclasses owned by the
//! small-structures port (igloo, shipwreck, ruined portal, ocean ruin, nether
//! fossil, end city): the static `StructureTemplate` coordinate transforms
//! (`StructureTemplate.transform`/`calculateRelativePosition`/
//! `calculateConnectedPosition`), a `StructureBlockInfo` filter and the
//! `TemplateStructurePiece` fields pieces need. The owned
//! `TemplateStructurePiece` port lives in
//! `structures/template_piece.rs`; this module mirrors the parts the small
//! structures use without touching that file.
//!
//! Ports:
//! - `TemplateStructurePiece`
//! - `StructureTemplate`
//!   (`transform`/`calculateRelativePosition`/`calculateConnectedPosition`,
//!   `filterBlocks`, `postProcess` data-marker loop)

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use mc_data::math::BlockPos;

use crate::structure::piece::{block, Mirror, PieceState, Rotation};
use crate::structure::template::{StructurePlaceSettings, StructureTemplate};
use crate::structure::{BoundingBox, StructureLevel};

/// `BlockPos.offset` (`BlockPos`) — `BlockPos` in `mc_data` has
/// no offset helper.
pub(crate) fn offset(pos: BlockPos, dx: i32, dy: i32, dz: i32) -> BlockPos {
    BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)
}

/// `BlockPos.below` (`BlockPos`).
pub(crate) fn below(pos: BlockPos) -> BlockPos {
    offset(pos, 0, -1, 0)
}

/// `StructureTemplate.transform` (`StructureTemplate`) — the
/// canonical port lives on `StructureTemplate`; this re-export keeps the
/// small-structure call sites readable.
pub(crate) fn transform(pos: BlockPos, mirror: Mirror, rotation: Rotation, pivot: BlockPos) -> BlockPos {
    StructureTemplate::transform(pos, mirror, rotation, pivot)
}

/// `StructureTemplate.calculateRelativePosition`
/// (`StructureTemplate`).
pub(crate) fn calculate_relative_position(settings: &StructurePlaceSettings, pos: BlockPos) -> BlockPos {
    StructureTemplate::calculate_relative_position(settings, pos)
}

/// `StructureTemplate.calculateConnectedPosition`
/// (`StructureTemplate`).
pub(crate) fn calculate_connected_position(
    settings1: &StructurePlaceSettings,
    connection1: BlockPos,
    settings2: &StructurePlaceSettings,
    connection2: BlockPos,
) -> BlockPos {
    StructureTemplate::calculate_connected_position(settings1, connection1, settings2, connection2)
}

/// `StructureTemplate.getBoundingBox(position, rotation, pivot, mirror)`
/// (`StructureTemplate`): `transform` both the origin and
/// `size - 1`, wrap them in a box and move it to `position`.
///
/// The owned `StructureTemplate::get_bounding_box` accessor is still being
/// ported by another worker; this is the same vanilla formula so the
/// small-structure pieces can build their constructor-time bounding boxes.
pub(crate) fn template_bounding_box(
    template: &StructureTemplate,
    position: BlockPos,
    settings: &StructurePlaceSettings,
) -> BoundingBox {
    let (size_x, size_y, size_z) = template.size();
    let delta = BlockPos::new(size_x - 1, size_y - 1, size_z - 1);
    let corner1 = transform(BlockPos::ZERO, settings.mirror, settings.rotation, settings.rotation_pivot);
    let corner2 = transform(delta, settings.mirror, settings.rotation, settings.rotation_pivot);
    BoundingBox::from_corners(corner1, corner2).moved(position.x, position.y, position.z)
}

/// `TemplateStructurePiece` state shared by the small-structure template
/// pieces (`TemplateStructurePiece`). `template_position` and the
/// settings are interior-mutable because vanilla mutates them inside
/// `postProcess` (`ShipwreckPiece.adjustPositionHeight`, `IglooPiece` shift,
/// `TemplateStructurePiece.postProcess`'s `setBoundingBox`), which the
/// `StructurePiece` trait takes as `&self`.
#[derive(Clone)]
pub struct TemplatePieceBase {
    /// `templateName` (`TemplateStructurePiece`).
    pub template_name: String,
    /// `template` (`TemplateStructurePiece`).
    pub template: Arc<StructureTemplate>,
    /// `placeSettings` (`TemplateStructurePiece`).
    pub place_settings: RefCell<StructurePlaceSettings>,
    /// `templatePosition` (`TemplateStructurePiece`).
    pub template_position: Cell<BlockPos>,
}

impl TemplatePieceBase {
    /// The `TemplateStructurePiece(...)` ctor (`TemplateStructurePiece`):
    /// pieces also `setOrientation(Direction.NORTH)` on their `PieceState`.
    pub fn new(
        template_name: String,
        template: Arc<StructureTemplate>,
        place_settings: StructurePlaceSettings,
        position: BlockPos,
    ) -> Self {
        Self {
            template_name,
            template,
            place_settings: RefCell::new(place_settings),
            template_position: Cell::new(position),
        }
    }

    /// `TemplateStructurePiece.postProcess` (`TemplateStructurePiece`):
    /// sets the settings' clip box, places the template, then resolves
    /// `DATA` structure-block markers and jigsaw `final_state` blocks.
    ///
    /// `handle_data_marker` gets `(marker_id, position, level, random,
    /// chunk_bb)` exactly like vanilla `handleDataMarker`
    /// (`TemplateStructurePiece`).
    #[allow(clippy::too_many_arguments)]
    pub fn post_process_template(
        &self,
        piece_state: &PieceState,
        level: &mut dyn StructureLevel,
        random: &mut mc_random::WorldgenRandom,
        chunk_bb: &BoundingBox,
        reference_pos: BlockPos,
        mut handle_data_marker: impl FnMut(&str, BlockPos, &mut dyn StructureLevel, &mut mc_random::WorldgenRandom, &BoundingBox),
    ) -> bool {
        let _ = piece_state;
        // `if (this.template.placeInWorld(...))` (`TemplateStructurePiece`):
        // BOTH marker loops live inside the branch, so a template that did not
        // place (empty palette, zero size, or `processBlockInfos` filtering
        // every block away) fires no data marker and replaces no jigsaw.
        let placed = {
            let mut settings = self.place_settings.borrow_mut();
            settings.bounding_box = Some(*chunk_bb);
            // `TemplateStructurePiece`: `this.boundingBox =
            // template.getBoundingBox(placeSettings, templatePosition)` — the
            // piece's `state.bounding_box` already holds that value (see the
            // module docs; `PieceState` is not mutable through `&self`).
            let mut wrng = crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
            self.template
                .place_in_world(level, self.template_position.get(), reference_pos, &mut settings, &mut wrng, 2)
        };
        if !placed {
            return false;
        }

        // `filterBlocks(templatePosition, placeSettings, Blocks.STRUCTURE_BLOCK)`
        // (`TemplateStructurePiece`).
        for info in self.filter_blocks(chunk_bb, "minecraft:structure_block") {
            let Some(nbt) = info.nbt.as_deref() else { continue };
            // `nbt.<StructureMode>read("mode", StructureMode.LEGACY_CODEC)`
            // (`TemplateStructurePiece`): `ExtraCodecs.legacyEnum` maps
            // the string through `StructureMode::valueOf`
            // (`ExtraCodecs`), i.e. the case-sensitive ENUM NAME,
            // and the templates store it in upper case (`"DATA"`); a value no
            // enum name matches is an error and a missing one throws
            // (`orElseThrow`), so neither is a data marker.
            if nbt.get_str("mode") != Some("DATA") {
                continue;
            }
            let marker = nbt.get_str("metadata").unwrap_or("");
            handle_data_marker(marker, info.pos, level, random, chunk_bb);
        }

        // `filterBlocks(..., Blocks.JIGSAW)` → `final_state`
        // (`TemplateStructurePiece`): a `final_state` that does not
        // parse is logged (`LOGGER.error`) and the jigsaw becomes air, the
        // `targetState` it started from.
        for info in self.filter_blocks(chunk_bb, "minecraft:jigsaw") {
            let Some(nbt) = info.nbt.as_deref() else { continue };
            let state_string = nbt.get_str("final_state").unwrap_or("minecraft:air");
            let target = parse_state_string(state_string).unwrap_or_else(|| {
                tracing::error!("Error while parsing blockstate {state_string} in jigsaw block @ {:?}", info.pos);
                mc_data::block::BlockState::AIR
            });
            level.set_block_state(info.pos, target);
        }
        true
    }

    /// `TemplateStructurePiece.move` needs the template position; helpers
    /// below expose it.
    /// `StructureTemplate.filterBlocks(templatePosition, placeSettings, block)`
    /// (`StructureTemplate`) with `absolute = true`, clipped to
    /// `chunk_bb` through the settings' bounding box.
    pub fn filter_blocks(
        &self,
        chunk_bb: &BoundingBox,
        block_name: &str,
    ) -> Vec<crate::structure::template::StructureBlockInfo> {
        let mut settings = self.place_settings.borrow_mut();
        settings.bounding_box = Some(*chunk_bb);
        self.template
            .filter_blocks(self.template_position.get(), &mut settings, block(block_name), true)
    }

    /// `TemplateStructurePiece.move` (`TemplateStructurePiece`):
    /// moves the bounding box and `templatePosition` together.
    pub fn move_piece(&self, piece_state: &mut PieceState, dx: i32, dy: i32, dz: i32) {
        piece_state.bounding_box.move_by(dx, dy, dz);
        let p = self.template_position.get();
        self.template_position.set(offset(p, dx, dy, dz));
    }
}

/// `BlockStateParser.parseForBlock(..., true).blockState()`
/// (`TemplateStructurePiece`): `namespace:path[key=value,...]` with an optional trailing `{nbt}` (read
/// and ignored for the state). `None` where the parser throws `CommandSyntaxException`: an unknown block, an
/// unknown or duplicated property, an invalid value, a malformed entry or an unclosed `[`.
pub(crate) fn parse_state_string(input: &str) -> Option<mc_data::block::BlockState> {
    let (name, mut rest) = match input.find(['[', '{']) {
        Some(at) => input.split_at(at),
        None => (input, ""),
    };
    if name.is_empty() {
        return None;
    }
    let mut props: Vec<(&str, &str)> = Vec::new();
    if let Some(body) = rest.strip_prefix('[') {
        let end = body.find(']')?;
        let inner = &body[..end];
        rest = &body[end + 1..];
        if !inner.trim().is_empty() {
            for entry in inner.split(',') {
                let (key, value) = entry.split_once('=')?;
                let (key, value) = (key.trim(), value.trim());
                if props.iter().any(|(seen, _)| *seen == key) {
                    return None;
                }
                props.push((key, value));
            }
        }
    }
    if !(rest.is_empty() || (rest.starts_with('{') && rest.ends_with('}'))) {
        return None;
    }
    // `Identifier.read` defaults the namespace to `minecraft`.
    if name.contains(':') {
        mc_data::block::state_from_name_and_props(name, &props)
    } else {
        mc_data::block::state_from_name_and_props(&format!("minecraft:{name}"), &props)
    }
}

#[cfg(test)]
mod marker_tests {
    use super::*;
    use crate::structure::piece::Rotation;
    use crate::structure::template::StructureTemplateManager;
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    use mc_nbt::Compound;
    use std::cell::RefCell;

    /// Records every surface a data marker can touch.
    struct Recorder {
        blocks: RefCell<std::collections::HashMap<(i32, i32, i32), BlockState>>,
        loot: RefCell<Vec<(BlockPos, String, i64)>>,
        entities: RefCell<Vec<(String, f64, f64, f64, Option<Compound>)>>,
        random: mc_random::RandomSource,
        seed: i64,
    }

    impl StructureLevel for Recorder {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            *self
                .blocks
                .borrow()
                .get(&(pos.x, pos.y, pos.z))
                .unwrap_or(&BlockState::AIR)
        }
        fn biome_at(&self, _pos: BlockPos) -> u16 {
            0
        }
        fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
            self.blocks.borrow_mut().insert((pos.x, pos.y, pos.z), state);
        }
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
        fn set_loot_block_entity(&mut self, pos: BlockPos, loot: &str, seed: i64) {
            self.loot.borrow_mut().push((pos, loot.to_string(), seed));
        }
        fn add_fresh_entity(
            &mut self,
            ty: &str,
            x: f64,
            y: f64,
            z: f64,
            nbt: Option<&Compound>,
        ) {
            self.entities
                .borrow_mut()
                .push((ty.to_string(), x, y, z, nbt.cloned()));
        }
        fn seed(&self) -> i64 {
            self.seed
        }
        fn random(&mut self) -> &mut mc_random::RandomSource {
            &mut self.random
        }
    }

    fn recorder(seed: i64) -> Recorder {
        Recorder {
            blocks: RefCell::new(std::collections::HashMap::new()),
            loot: RefCell::new(Vec::new()),
            entities: RefCell::new(Vec::new()),
            random: mc_random::RandomSource::create(seed),
            seed,
        }
    }

    /// The `16` "no postprocessing mark" bit decides whether
    /// `LevelChunk.postProcessGeneration` re-runs the shape pass, so
    /// `updateShapeAtEdge`'s `updateMode & -2` must keep it clear
    /// (`StructureTemplate`).
    #[test]
    fn edge_mean_update_flags_keep_the_postprocess_mark() {
        assert_eq!(3 & -2, 2, "tree decoration flags 3 -> 2");
        assert_eq!(2 & -2, 2, "template flags 2 -> 2");
        assert_eq!(18 & -2, 18, "SinglePoolElement flags 18 stay 18 (bit 16 set)");
        assert_eq!(18 & 16, 16, "18 sets the no-mark bit");
    }

    /// `EndCityPieces` guards the chest seeding with
    /// `chunkBB.isInside(position.below())`: a marker on the chunk box's
    /// bottom layer seats its chest one block outside and must not draw.
    #[test]
    fn end_city_chest_guard_rejects_a_chest_outside_the_chunk_box() {
        let marker = BlockPos::new(10, 64, 10);
        let chest = below(marker);
        let inside_box = BoundingBox::new(0, 63, 0, 20, 80, 20);
        let outside_box = BoundingBox::new(0, 64, 0, 20, 80, 20);
        assert!(inside_box.is_inside_pos(chest));
        assert!(
            !outside_box.is_inside_pos(chest),
            "a chest at the box's min Y - 1 is outside it"
        );
    }

    /// `OceanRuinPieces` puts the drowned at the block's bottom
    /// centre (`snapTo(BlockPos, 0, 0)` -> `Vec3.atBottomCenterOf`,
    /// `Entity`, `Vec3`) and clears the marker to
    /// air only above sea level.
    #[test]
    fn ocean_ruin_drowned_center_and_sea_level_rule() {
        let marker = BlockPos::new(5, 40, -7);
        let (sx, sz) = (marker.x as f64 + 0.5, marker.z as f64 + 0.5);
        assert_eq!((sx, marker.y as f64, sz), (5.5, 40.0, -6.5));
        assert!(marker.y <= 63, "40 is below sea level 63 -> water");
        let above = BlockPos::new(5, 64, -7);
        assert!(above.y > 63, "64 is above sea level -> air");
    }

    /// A template whose palette is empty must fire no marker:
    /// `TemplateStructurePiece.postProcess` runs both marker loops inside
    /// `if (placeInWorld(...))` (`TemplateStructurePiece`).
    #[test]
    fn a_template_that_places_nothing_fires_no_data_marker() {
        let templates = StructureTemplateManager::new();
        // An id no source has resolves to the empty template
        // (`StructureTemplateManager`, `StructureTemplate::empty`).
        let template = templates
            .get_or_create("beichen_probe:nonexistent")
            .expect("empty template");
        assert!(template.palettes.is_empty());
        let settings = StructurePlaceSettings {
            rotation: Rotation::None,
            ignore_entities: true,
            ..Default::default()
        };
        let position = BlockPos::new(0, 64, 0);
        let base =
            TemplatePieceBase::new("beichen_probe:nonexistent".to_string(), template, settings, position);
        let mut level = recorder(1);
        let mut random = mc_random::WorldgenRandom::new(mc_random::RandomSource::create(1));
        let fired = std::cell::Cell::new(0u32);
        let chunk_bb = BoundingBox::new(0, 64, 0, 15, 79, 15);
        let placed = base.post_process_template(
            &PieceState::new(0, chunk_bb),
            &mut level,
            &mut random,
            &chunk_bb,
            position,
            |_marker, _pos, _level, _random, _bb| fired.set(fired.get() + 1),
        );
        assert!(!placed, "the empty template must not report a placement");
        assert_eq!(
            fired.get(),
            0,
            "no marker may fire when placeInWorld returned false"
        );
    }
}

#[cfg(test)]
mod final_state_tests {
    use super::*;
    use crate::structure::template::StructureTemplateManager;

    /// `TemplateStructurePiece.postProcess` (`TemplateStructurePiece`): a `final_state` that does not
    /// parse (`CommandSyntaxException`) is logged and the jigsaw becomes air; the caller maps `None` to air.
    #[test]
    fn an_unparsable_final_state_is_rejected_not_a_panic() {
        for bad in [
            "minecraft:not_a_block",
            "minecraft:stone[no_such_property=1]",
            "minecraft:stone[",
            "minecraft:oak_stairs[facing=up]",
            "minecraft:oak_stairs[facing=east,facing=west]",
            "minecraft:oak_stairs[facing]",
            "",
            "#minecraft:logs",
        ] {
            assert_eq!(parse_state_string(bad), None, "{bad}");
        }
        let stairs = parse_state_string("minecraft:oak_stairs[facing=east,half=top]").unwrap();
        assert_eq!(stairs.property("facing"), Some("east"));
        assert_eq!(stairs.property("half"), Some("top"));
        assert_eq!(parse_state_string("minecraft:air"), Some(mc_data::block::BlockState::AIR));
        assert_eq!(parse_state_string("air"), Some(mc_data::block::BlockState::AIR), "the namespace defaults to minecraft");
    }

    /// Every `final_state` the embedded templates carry parses (the strict parser must not turn a shipped jigsaw into
    /// air).
    #[test]
    fn every_shipped_final_state_parses() {
        let templates = StructureTemplateManager::new();
        let mut checked = 0;
        for id in crate::structure::assets::structure_nbt_ids() {
            let template = templates.get_or_create(id).unwrap();
            for palette in &template.palettes {
                for info in palette.blocks() {
                    if info.state.block().name() != "minecraft:jigsaw" {
                        continue;
                    }
                    let Some(state) = info.nbt.as_deref().and_then(|n| n.get_str("final_state")) else { continue };
                    assert!(parse_state_string(state).is_some(), "{id}: {state}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 1000, "only {checked} final_state strings found");
    }
}
