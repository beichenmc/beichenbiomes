//! `RuinedPortalStructure`
//! (260 lines) and `RuinedPortalPiece` (353 lines): weighted `setups`
//! (placement, air pocket, mossiness, vines, blackstone), a template pick and
//! `findSuitableY`'s noise-column projection.

use std::cell::RefCell;

use crate::structure::piece::block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_data::tags::block_contains;
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{Direction, Mirror, PieceState, Rotation, StructurePiece};
use crate::structure::pool::LiquidSettings;
use crate::structure::processor::{
    BlockAgeProcessor, BlockEntityModifier, BlockIgnoreProcessor, BlackstoneReplaceProcessor,
    LavaSubmergedBlockProcessor, PosRuleTest, Processor, ProcessorRule, ProtectedBlockProcessor,
    RuleProcessor,
};
use crate::structure::structures::igloo::shared_template::{below, TemplatePieceBase};
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, HeightmapType, StructureBehavior,
    StructureLevel,
};
use crate::feature::rule_test::RuleTest;

/// `STRUCTURE_LOCATION_PORTALS` (`RuinedPortalStructure`).
const LOCATION_PORTALS: [&str; 10] = [
    "minecraft:ruined_portal/portal_1",
    "minecraft:ruined_portal/portal_2",
    "minecraft:ruined_portal/portal_3",
    "minecraft:ruined_portal/portal_4",
    "minecraft:ruined_portal/portal_5",
    "minecraft:ruined_portal/portal_6",
    "minecraft:ruined_portal/portal_7",
    "minecraft:ruined_portal/portal_8",
    "minecraft:ruined_portal/portal_9",
    "minecraft:ruined_portal/portal_10",
];
/// `STRUCTURE_LOCATION_GIANT_PORTALS` (`RuinedPortalStructure`).
const LOCATION_GIANT_PORTALS: [&str; 3] = [
    "minecraft:ruined_portal/giant_portal_1",
    "minecraft:ruined_portal/giant_portal_2",
    "minecraft:ruined_portal/giant_portal_3",
];
/// `PROBABILITY_OF_GIANT_PORTAL` (`RuinedPortalStructure`).
const PROBABILITY_OF_GIANT_PORTAL: f32 = 0.05;
/// `MIN_Y_INDEX` (`RuinedPortalStructure`).
const MIN_Y_INDEX: i32 = 15;
const PROBABILITY_OF_MAGMA_INSTEAD_OF_NETHERRACK: f32 = 0.07;
const PROBABILITY_OF_MAGMA_INSTEAD_OF_LAVA: f32 = 0.2;
const PROBABILITY_OF_GOLD_GONE: f32 = 0.3;

/// `RuinedPortalPiece.VerticalPlacement` (`RuinedPortalPiece`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalPlacement {
    OnLandSurface,
    PartlyBuried,
    OnOceanFloor,
    InMountain,
    Underground,
    InNether,
}

impl VerticalPlacement {
    /// `StringRepresentable.fromEnum` (`RuinedPortalPiece`).
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "on_land_surface" => Self::OnLandSurface,
            "partly_buried" => Self::PartlyBuried,
            "on_ocean_floor" => Self::OnOceanFloor,
            "in_mountain" => Self::InMountain,
            "underground" => Self::Underground,
            "in_nether" => Self::InNether,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::OnLandSurface => "on_land_surface",
            Self::PartlyBuried => "partly_buried",
            Self::OnOceanFloor => "on_ocean_floor",
            Self::InMountain => "in_mountain",
            Self::Underground => "underground",
            Self::InNether => "in_nether",
        }
    }

    /// `RuinedPortalPiece.getHeightMapType` (`RuinedPortalPiece`).
    pub fn heightmap(self) -> HeightmapType {
        if self == Self::OnOceanFloor {
            HeightmapType::OceanFloorWg
        } else {
            HeightmapType::WorldSurfaceWg
        }
    }
}

/// `RuinedPortalStructure.Setup` (`RuinedPortalStructure`).
#[derive(Clone, Debug)]
pub struct Setup {
    pub placement: VerticalPlacement,
    pub air_pocket_probability: f32,
    pub mossiness: f32,
    pub overgrown: bool,
    pub vines: bool,
    pub can_be_cold: bool,
    pub replace_with_blackstone: bool,
    pub weight: f32,
}

impl Setup {
    fn from_json(v: &Value) -> Result<Self, String> {
        let placement = v
            .get("placement")
            .and_then(Value::as_str)
            .and_then(VerticalPlacement::from_name)
            .ok_or("ruined portal setup without a valid `placement`")?;
        Ok(Self {
            placement,
            air_pocket_probability: v.get("air_pocket_probability").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            mossiness: v.get("mossiness").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            overgrown: v.get("overgrown").and_then(Value::as_bool).unwrap_or(false),
            vines: v.get("vines").and_then(Value::as_bool).unwrap_or(false),
            can_be_cold: v.get("can_be_cold").and_then(Value::as_bool).unwrap_or(false),
            replace_with_blackstone: v
                .get("replace_with_blackstone")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            weight: v.get("weight").and_then(Value::as_f64).unwrap_or(1.0) as f32,
        })
    }
}

/// `RuinedPortalPiece.Properties` (`RuinedPortalPiece`).
#[derive(Clone, Debug, Default)]
pub struct Properties {
    pub cold: bool,
    pub mossiness: f32,
    pub air_pocket: bool,
    pub overgrown: bool,
    pub vines: bool,
    pub replace_with_blackstone: bool,
}

/// `RuinedPortalPiece` (`RuinedPortalPiece`).
pub struct RuinedPortalPiece {
    state: PieceState,
    base: TemplatePieceBase,
    vertical_placement: VerticalPlacement,
    properties: Properties,
    /// The piece's `placeSettings` are rebuilt by `make_settings` for
    /// `postProcess`'s own placement pass; the processors are shared with the
    /// base settings.
    pub settings: RefCell<StructurePlaceSettings>,
}

impl RuinedPortalPiece {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        templates: &StructureTemplateManager,
        template_position: BlockPos,
        vertical_placement: VerticalPlacement,
        properties: Properties,
        template_location: &str,
        rotation: Rotation,
        mirror: Mirror,
        pivot: BlockPos,
    ) -> Self {
        let settings = make_settings(mirror, rotation, vertical_placement, pivot, &properties);
        let template = templates
            .get_or_create(template_location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(&template, template_position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(template_location.to_string(), template, settings.clone(), template_position),
            vertical_placement,
            properties,
            settings: RefCell::new(settings),
        }
    }

    /// `VerticalPlacement` accessor for tests/readers.
    pub fn vertical_placement(&self) -> VerticalPlacement {
        self.vertical_placement
    }

    /// `RuinedPortalPiece.postProcess` (`RuinedPortalPiece`).
    fn extend_and_decorate(
        &self,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        reference_pos: BlockPos,
    ) {
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(
            &self.base.template,
            self.base.template_position.get(),
            &self.base.place_settings.borrow(),
        );
        let center = bounding_box.get_center();
        if !chunk_bb.is_inside_pos(center) {
            return;
        }
        // `chunkBB.encapsulate(boundingBox)` (`RuinedPortalPiece`).
        let mut work_bb = *chunk_bb;
        work_bb.encapsulate(&bounding_box);
        self.base.post_process_template(
            &self.state,
            level,
            random,
            &work_bb,
            reference_pos,
            |_marker, _pos, _level, _random, _bb| {},
        );
        // `TemplateStructurePiece.postProcess` reassigns
        // `this.boundingBox = template.getBoundingBox(placeSettings,
        // templatePosition)` (`TemplateStructurePiece`), and
        // `spreadNetherrack`/`addNetherrackDripColumnsBelowPortal`
        // (`RuinedPortalPiece`) read *that* box, not
        // the chunk clip box: the drip scan starts at `boundingBox.minY()` and
        // the accept band is `Math.abs(y - boundingBox.minY()) <= 3`. The
        // reassigned box is the template box (`StructureTemplate.
        // getBoundingBox`, `StructureTemplate`), which is also
        // this piece's `state.bounding_box`.
        let piece_bb = bounding_box;
        self.spread_netherrack(random, level, &piece_bb);
        self.add_netherrack_drip_columns_below_portal(random, level, &piece_bb);
        if self.properties.vines || self.properties.overgrown {
            let bb = self.state.bounding_box;
            for x in bb.min_x..=bb.max_x {
                for y in bb.min_y..=bb.max_y {
                    for z in bb.min_z..=bb.max_z {
                        let pos = BlockPos::new(x, y, z);
                        if self.properties.vines {
                            self.maybe_add_vines(random, level, pos);
                        }
                        if self.properties.overgrown {
                            self.maybe_add_leaves_above(random, level, pos);
                        }
                    }
                }
            }
        }
    }

    /// `maybeAddVines` (`RuinedPortalPiece`).
    fn maybe_add_vines(&self, random: &mut WorldgenRandom, level: &mut dyn StructureLevel, pos: BlockPos) {
        let state = level.block_state(pos);
        if !state.is_air() && state.block() != block("minecraft:vine") {
            let direction = Direction::PLANE_HORIZONTAL[random.next_int_bound(4) as usize];
            let (dx, dy, dz) = direction.step();
            let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            if level.block_state(neighbour).is_air() {
                // `Block.isFaceFull(state.getCollisionShape(level, pos), direction)`
                // (`RuinedPortalPiece`): the `sturdy_faces` table
                // records `isFaceSturdy(.., SupportType.FULL)`.
                if state.is_face_sturdy(direction.get_3d_data_value() as u8) {
                    let vine_dir = direction.opposite().name();
                    let vine = block("minecraft:vine")
                        .default_state()
                        .with_property(vine_dir, "true")
                        .unwrap_or_else(|| block("minecraft:vine").default_state());
                    level.set_block_state(neighbour, vine);
                }
            }
        }
    }

    /// `maybeAddLeavesAbove` (`RuinedPortalPiece`).
    fn maybe_add_leaves_above(&self, random: &mut WorldgenRandom, level: &mut dyn StructureLevel, pos: BlockPos) {
        if random.next_float() < 0.5
            && level.block_state(pos).block() == block("minecraft:netherrack")
            && level.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z)).is_air()
        {
            let leaves = block("minecraft:jungle_leaves")
                .default_state()
                .with_property("persistent", "true")
                .unwrap();
            level.set_block_state(BlockPos::new(pos.x, pos.y + 1, pos.z), leaves);
        }
    }

    /// `addNetherrackDripColumnsBelowPortal` (`RuinedPortalPiece`).
    fn add_netherrack_drip_columns_below_portal(
        &self,
        random: &mut WorldgenRandom,
        level: &mut dyn StructureLevel,
        bb: &BoundingBox,
    ) {
        for x in bb.min_x + 1..bb.max_x {
            for z in bb.min_z + 1..bb.max_z {
                let pos = BlockPos::new(x, bb.min_y, z);
                if level.block_state(pos).block() == block("minecraft:netherrack") {
                    self.add_netherrack_drip_column(random, level, BlockPos::new(x, bb.min_y - 1, z));
                }
            }
        }
    }

    /// `addNetherrackDripColumn` (`RuinedPortalPiece`).
    fn add_netherrack_drip_column(
        &self,
        random: &mut WorldgenRandom,
        level: &mut dyn StructureLevel,
        pos: BlockPos,
    ) {
        let mut current = pos;
        self.place_netherrack_or_magma(random, level, current);
        let mut remaining = 8;
        while remaining > 0 && random.next_float() < 0.5 {
            current = below(current);
            remaining -= 1;
            self.place_netherrack_or_magma(random, level, current);
        }
    }

    /// `spreadNetherrack` (`RuinedPortalPiece`).
    fn spread_netherrack(&self, random: &mut WorldgenRandom, level: &mut dyn StructureLevel, bb: &BoundingBox) {
        let follow_ground_surface = self.vertical_placement == VerticalPlacement::OnLandSurface
            || self.vertical_placement == VerticalPlacement::OnOceanFloor;
        let center = bb.get_center();
        let probs: [f32; 14] = [
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.9, 0.8, 0.7, 0.6, 0.4, 0.2,
        ];
        let max_distance = probs.len() as i32;
        let average_width = (bb.x_span() + bb.z_span()) / 2;
        let distance_adjustment = random.next_int_bound(1.max(8 - average_width / 2));
        for x in center.x - max_distance..=center.x + max_distance {
            for z in center.z - max_distance..=center.z + max_distance {
                let distance = (x - center.x).abs() + (z - center.z).abs();
                let adjusted = 0.max(distance + distance_adjustment);
                if adjusted >= max_distance {
                    continue;
                }
                if random.next_double() < probs[adjusted as usize] as f64 {
                    let surface_y = level.height(self.vertical_placement.heightmap(), x, z) - 1;
                    let y = if follow_ground_surface {
                        surface_y
                    } else {
                        bb.min_y.min(surface_y)
                    };
                    let pos = BlockPos::new(x, y, z);
                    if (y - bb.min_y).abs() <= 3
                        && self.can_block_be_replaced_by_netherrack_or_magma(level, pos)
                    {
                        self.place_netherrack_or_magma(random, level, pos);
                        if self.properties.overgrown {
                            self.maybe_add_leaves_above(random, level, pos);
                        }
                        self.add_netherrack_drip_column(random, level, BlockPos::new(x, y - 1, z));
                    }
                }
            }
        }
    }

    /// `canBlockBeReplacedByNetherrackOrMagma` (`RuinedPortalPiece`).
    fn can_block_be_replaced_by_netherrack_or_magma(&self, level: &dyn StructureLevel, pos: BlockPos) -> bool {
        let state = level.block_state(pos);
        let b = state.block();
        !state.is_air()
            && b != block("minecraft:obsidian")
            && !block_contains("minecraft:features_cannot_replace", b.0)
            && (self.vertical_placement == VerticalPlacement::InNether
                || b != block("minecraft:lava"))
    }

    /// `placeNetherrackOrMagma` (`RuinedPortalPiece`).
    fn place_netherrack_or_magma(&self, random: &mut WorldgenRandom, level: &mut dyn StructureLevel, pos: BlockPos) {
        // `if (this.canBlockBeReplacedByNetherrackOrMagma(level, pos))` (`RuinedPortalPiece`): the guard
        // also skips the magma draw when the cell is not replaceable (air pockets, obsidian, lava, cannot-replace).
        if !self.can_block_be_replaced_by_netherrack_or_magma(level, pos) {
            return;
        }
        let st = if !self.properties.cold && random.next_float() < PROBABILITY_OF_MAGMA_INSTEAD_OF_NETHERRACK {
            block("minecraft:magma_block").default_state()
        } else {
            block("minecraft:netherrack").default_state()
        };
        level.set_block_state(pos, st);
    }
}

/// `makeSettings` (`RuinedPortalPiece`).
pub fn make_settings(
    mirror: Mirror,
    rotation: Rotation,
    vertical_placement: VerticalPlacement,
    pivot: BlockPos,
    properties: &Properties,
) -> StructurePlaceSettings {
    let ignore = if properties.air_pocket {
        Processor::BlockIgnore(BlockIgnoreProcessor {
            blocks: vec!["minecraft:structure_block".to_string()],
        })
    } else {
        Processor::BlockIgnore(BlockIgnoreProcessor {
            blocks: vec!["minecraft:structure_block".to_string(), "minecraft:air".to_string()],
        })
    };
    // `RuinedPortalPiece`: gold→air (30%), lava rule, and
    // netherrack→magma (7%) unless cold.
    let mut rules = vec![block_replace_rule("minecraft:gold_block", PROBABILITY_OF_GOLD_GONE, "minecraft:air")];
    rules.push(lava_processor_rule(vertical_placement, properties));
    if !properties.cold {
        rules.push(block_replace_rule(
            "minecraft:netherrack",
            PROBABILITY_OF_MAGMA_INSTEAD_OF_NETHERRACK,
            "minecraft:magma_block",
        ));
    }
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.mirror = mirror;
    settings.set_rotation_pivot(pivot);
    settings.processors.push(ignore);
    settings.processors.push(Processor::Rule(RuleProcessor { rules }));
    settings.processors.push(Processor::BlockAge(BlockAgeProcessor {
        mossiness: properties.mossiness,
    }));
    settings.processors.push(Processor::ProtectedBlocks(ProtectedBlockProcessor {
        cannot_replace: crate::feature::blocks::BlockSet::Tag(
            "minecraft:features_cannot_replace".to_string(),
        ),
    }));
    settings.processors.push(Processor::LavaSubmergedBlock(LavaSubmergedBlockProcessor));
    if properties.replace_with_blackstone {
        settings.processors.push(Processor::BlackstoneReplace(BlackstoneReplaceProcessor));
    }
    settings.liquid_settings = LiquidSettings::ApplyWaterlogging;
    settings
}

/// `getBlockReplaceRule(source, probability, target)` (`RuinedPortalPiece`).
fn block_replace_rule(source: &str, probability: f32, target: &str) -> ProcessorRule {
    ProcessorRule {
        input_predicate: RuleTest::RandomBlockMatch {
            block: block(source),
            probability,
        },
        location_predicate: RuleTest::AlwaysTrue,
        pos_predicate: PosRuleTest::AlwaysTrue,
        output_state: block(target).default_state(),
        block_entity_modifier: BlockEntityModifier::Passthrough,
    }
}

/// `getLavaProcessorRule` (`RuinedPortalPiece`).
fn lava_processor_rule(vertical_placement: VerticalPlacement, properties: &Properties) -> ProcessorRule {
    if vertical_placement == VerticalPlacement::OnOceanFloor {
        ProcessorRule {
            input_predicate: RuleTest::BlockMatch(block("minecraft:lava")),
            location_predicate: RuleTest::AlwaysTrue,
            pos_predicate: PosRuleTest::AlwaysTrue,
            output_state: block("minecraft:magma_block").default_state(),
            block_entity_modifier: BlockEntityModifier::Passthrough,
        }
    } else if properties.cold {
        ProcessorRule {
            input_predicate: RuleTest::BlockMatch(block("minecraft:lava")),
            location_predicate: RuleTest::AlwaysTrue,
            pos_predicate: PosRuleTest::AlwaysTrue,
            output_state: block("minecraft:netherrack").default_state(),
            block_entity_modifier: BlockEntityModifier::Passthrough,
        }
    } else {
        ProcessorRule {
            input_predicate: RuleTest::RandomBlockMatch {
                block: block("minecraft:lava"),
                probability: PROBABILITY_OF_MAGMA_INSTEAD_OF_LAVA,
            },
            location_predicate: RuleTest::AlwaysTrue,
            pos_predicate: PosRuleTest::AlwaysTrue,
            output_state: block("minecraft:magma_block").default_state(),
            block_entity_modifier: BlockEntityModifier::Passthrough,
        }
    }
}

impl StructurePiece for RuinedPortalPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.RUINED_PORTAL`.
    fn get_type_name(&self) -> &'static str {
        "RUPO"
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
        self.extend_and_decorate(level, random, chunk_bb, reference_pos);
    }
}

/// `RuinedPortalStructure` (`RuinedPortalStructure`).
pub struct RuinedPortalStructure {
    /// `setups` (`RuinedPortalStructure`).
    pub setups: Vec<Setup>,
}

impl RuinedPortalStructure {
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let setups = v
            .get("setups")
            .and_then(Value::as_array)
            .ok_or("ruined_portal without `setups`")?
            .iter()
            .map(Setup::from_json)
            .collect::<Result<Vec<_>, String>>()?;
        if setups.is_empty() {
            return Err("ruined_portal with empty `setups`".to_string());
        }
        Ok(Self { setups })
    }

    /// `sample` (`RuinedPortalStructure`).
    fn sample(random: &mut WorldgenRandom, limit: f32) -> bool {
        if limit == 0.0 {
            false
        } else if limit == 1.0 {
            true
        } else {
            random.next_float() < limit
        }
    }

    /// `isCold` (`RuinedPortalStructure`): the piece's biome
    /// `coldEnoughToSnow` test at the origin.
    fn is_cold(ctx: &GenerationContext, pos: BlockPos) -> bool {
        let biome = ctx.biome_at_quart(pos.x >> 2, pos.y >> 2, pos.z >> 2);
        crate::feature::climate::cold_enough_to_snow(
            biome,
            pos.x,
            pos.y,
            pos.z,
            ctx.chunk_generator.sea_level(),
        )
    }

    /// `getRandomWithinInterval` (`RuinedPortalStructure`).
    fn get_random_within_interval(random: &mut WorldgenRandom, min_preferred: i32, max: i32) -> i32 {
        if min_preferred < max {
            crate::structure::structures::igloo::shared_scattered::wrng_between(random, min_preferred, max)
        } else {
            max
        }
    }

    /// `findSuitableY` (`RuinedPortalStructure`): walk down from
    /// the placement-specific start until three of the four bounding-box
    /// corners are opaque at that Y.
    fn find_suitable_y(
        random: &mut WorldgenRandom,
        ctx: &GenerationContext,
        rs: &mut RandomState,
        vertical_placement: VerticalPlacement,
        air_pocket: bool,
        surface_y_at_center: i32,
        y_span: i32,
        bounding_box: &BoundingBox,
    ) -> i32 {
        let min_y = ctx.height_accessor.min_y() + MIN_Y_INDEX;
        let new_y = if vertical_placement == VerticalPlacement::InNether {
            if air_pocket {
                crate::structure::structures::igloo::shared_scattered::wrng_between(random, 32, 100)
            } else if random.next_float() < 0.5 {
                crate::structure::structures::igloo::shared_scattered::wrng_between(random, 27, 29)
            } else {
                crate::structure::structures::igloo::shared_scattered::wrng_between(random, 29, 100)
            }
        } else if vertical_placement == VerticalPlacement::InMountain {
            let max_y = surface_y_at_center - y_span;
            Self::get_random_within_interval(random, 70, max_y)
        } else if vertical_placement == VerticalPlacement::Underground {
            let max_y = surface_y_at_center - y_span;
            Self::get_random_within_interval(random, min_y, max_y)
        } else if vertical_placement == VerticalPlacement::PartlyBuried {
            surface_y_at_center - y_span + crate::structure::structures::igloo::shared_scattered::wrng_between(random, 2, 8)
        } else {
            surface_y_at_center
        };

        let corners = [
            BlockPos::new(bounding_box.min_x, 0, bounding_box.min_z),
            BlockPos::new(bounding_box.max_x, 0, bounding_box.min_z),
            BlockPos::new(bounding_box.min_x, 0, bounding_box.max_z),
            BlockPos::new(bounding_box.max_x, 0, bounding_box.max_z),
        ];
        let columns: Vec<_> = corners
            .iter()
            .map(|p| ctx.chunk_generator.get_base_column(p.x, p.z, &ctx.height_accessor, rs))
            .collect();
        let heightmap = vertical_placement.heightmap();

        let mut projected_y = new_y;
        while projected_y > min_y {
            let mut corners_on_solid_ground = 0;
            for column in &columns {
                let state = column.get_block(projected_y);
                // `heightmap.isOpaque().test(blockState)`
                // (`RuinedPortalStructure`) — the landed predicate
                // lives on `HeightmapType` (`feature/blocks.rs:322`).
                if !heightmap.is_opaque(state) {
                    continue;
                }
                corners_on_solid_ground += 1;
                if corners_on_solid_ground == 3 {
                    return projected_y;
                }
            }
            projected_y -= 1;
        }
        projected_y
    }
}

impl StructureBehavior for RuinedPortalStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:ruined_portal"
    }

    /// `RuinedPortalStructure.findGenerationPoint`
    /// (`RuinedPortalStructure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let mut properties = Properties::default();
        let chosen_setup = if self.setups.len() > 1 {
            let total: f32 = self.setups.iter().map(|s| s.weight).sum();
            let mut pick = random.next_float();
            let mut chosen = None;
            for s in &self.setups {
                pick -= s.weight / total;
                if pick < 0.0 {
                    chosen = Some(s);
                    break;
                }
            }
            chosen?
        } else {
            &self.setups[0]
        };
        properties.air_pocket = Self::sample(random, chosen_setup.air_pocket_probability);
        properties.mossiness = chosen_setup.mossiness;
        properties.overgrown = chosen_setup.overgrown;
        properties.vines = chosen_setup.vines;
        properties.replace_with_blackstone = chosen_setup.replace_with_blackstone;
        
        let template_location = if random.next_float() < PROBABILITY_OF_GIANT_PORTAL {
            LOCATION_GIANT_PORTALS[random.next_int_bound(LOCATION_GIANT_PORTALS.len() as i32) as usize]
        } else {
            LOCATION_PORTALS[random.next_int_bound(LOCATION_PORTALS.len() as i32) as usize]
        };
        let template = ctx.templates.get_or_create(template_location).ok()?;
        let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
        let mirror = if random.next_float() < 0.5 { Mirror::None } else { Mirror::FrontBack };
        let (size_x, _, size_z) = template.size();
        let pivot = BlockPos::new(size_x / 2, 0, size_z / 2);
        
        let base_position = BlockPos::new(ctx.chunk_pos.x << 4, 0, ctx.chunk_pos.z << 4);
        let mut bb_settings = StructurePlaceSettings::default();
        bb_settings.rotation = rotation;
        bb_settings.mirror = mirror;
        bb_settings.set_rotation_pivot(pivot);
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(&template, base_position, &bb_settings);
        let center = bounding_box.get_center();
        let surface_y = ctx
            .chunk_generator
            .get_base_height(
                center.x,
                center.z,
                chosen_setup.placement.heightmap(),
                &ctx.height_accessor,
                rs,
            )
            - 1;
        let projected_y = Self::find_suitable_y(
            random,
            ctx,
            rs,
            chosen_setup.placement,
            properties.air_pocket,
            surface_y,
            bounding_box.y_span(),
            &bounding_box,
        );
        let origin = BlockPos::new(base_position.x, projected_y, base_position.z);
        Some(GenerationStub::deferred(origin, move |builder| {
            if chosen_setup.can_be_cold {
                properties.cold = Self::is_cold(ctx, origin);
            }
            builder.add_piece(Box::new(RuinedPortalPiece::new(
                ctx.templates,
                origin,
                chosen_setup.placement,
                properties,
                template_location,
                rotation,
                mirror,
                pivot,
            )));
        }))
    }
}
