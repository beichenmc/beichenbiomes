//! `OceanRuinStructure`
//! (77 lines) and `OceanRuinPieces` (403 lines): warm/cold ruins, large
//! + cluster rolls, integrity degradation and the `getHeight` ocean-floor
//! snap.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::WorldgenRandom;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::feature::blocks::fluid_state_of;
use crate::structure::finalize_spawn::finalize_structure_entity;
use crate::structure::piece::{Direction, Mirror, PieceState, Rotation, StructurePiece};
use crate::structure::pool::LiquidSettings;
use crate::structure::processor::{
    BlockEntityModifier, BlockIgnoreProcessor, BlockRotProcessor, CappedProcessor, PosRuleTest,
    Processor, ProcessorRule, RuleProcessor,
};
use crate::structure::structures::igloo::shared_template::{
    offset, transform, TemplatePieceBase,
};
use crate::structure::template::{StructurePlaceSettings, StructureTemplateManager};
use crate::structure::{
    on_top_of_chunk_center, BoundingBox, GenerationContext, GenerationStub, HeightmapType,
    StructureBehavior, StructureLevel,
};
use crate::feature::providers::IntProvider;
use crate::feature::rule_test::RuleTest;

/// `OceanRuinStructure.Type` (`OceanRuinStructure`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Warm,
    Cold,
}

impl Type {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "warm" => Self::Warm,
            "cold" => Self::Cold,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Cold => "cold",
        }
    }
}

/// `WARM_RUINS` (`OceanRuinPieces`).
const WARM_RUINS: [&str; 8] = [
    "minecraft:underwater_ruin/warm_1",
    "minecraft:underwater_ruin/warm_2",
    "minecraft:underwater_ruin/warm_3",
    "minecraft:underwater_ruin/warm_4",
    "minecraft:underwater_ruin/warm_5",
    "minecraft:underwater_ruin/warm_6",
    "minecraft:underwater_ruin/warm_7",
    "minecraft:underwater_ruin/warm_8",
];
/// `RUINS_BRICK` (`OceanRuinPieces`).
const RUINS_BRICK: [&str; 8] = [
    "minecraft:underwater_ruin/brick_1",
    "minecraft:underwater_ruin/brick_2",
    "minecraft:underwater_ruin/brick_3",
    "minecraft:underwater_ruin/brick_4",
    "minecraft:underwater_ruin/brick_5",
    "minecraft:underwater_ruin/brick_6",
    "minecraft:underwater_ruin/brick_7",
    "minecraft:underwater_ruin/brick_8",
];
/// `RUINS_CRACKED` (`OceanRuinPieces`).
const RUINS_CRACKED: [&str; 8] = [
    "minecraft:underwater_ruin/cracked_1",
    "minecraft:underwater_ruin/cracked_2",
    "minecraft:underwater_ruin/cracked_3",
    "minecraft:underwater_ruin/cracked_4",
    "minecraft:underwater_ruin/cracked_5",
    "minecraft:underwater_ruin/cracked_6",
    "minecraft:underwater_ruin/cracked_7",
    "minecraft:underwater_ruin/cracked_8",
];
/// `RUINS_MOSSY` (`OceanRuinPieces`).
const RUINS_MOSSY: [&str; 8] = [
    "minecraft:underwater_ruin/mossy_1",
    "minecraft:underwater_ruin/mossy_2",
    "minecraft:underwater_ruin/mossy_3",
    "minecraft:underwater_ruin/mossy_4",
    "minecraft:underwater_ruin/mossy_5",
    "minecraft:underwater_ruin/mossy_6",
    "minecraft:underwater_ruin/mossy_7",
    "minecraft:underwater_ruin/mossy_8",
];
/// `BIG_RUINS_BRICK` (`OceanRuinPieces`).
const BIG_RUINS_BRICK: [&str; 4] = [
    "minecraft:underwater_ruin/big_brick_1",
    "minecraft:underwater_ruin/big_brick_2",
    "minecraft:underwater_ruin/big_brick_3",
    "minecraft:underwater_ruin/big_brick_8",
];
/// `BIG_RUINS_MOSSY` (`OceanRuinPieces`).
const BIG_RUINS_MOSSY: [&str; 4] = [
    "minecraft:underwater_ruin/big_mossy_1",
    "minecraft:underwater_ruin/big_mossy_2",
    "minecraft:underwater_ruin/big_mossy_3",
    "minecraft:underwater_ruin/big_mossy_8",
];
/// `BIG_RUINS_CRACKED` (`OceanRuinPieces`).
const BIG_RUINS_CRACKED: [&str; 4] = [
    "minecraft:underwater_ruin/big_cracked_1",
    "minecraft:underwater_ruin/big_cracked_2",
    "minecraft:underwater_ruin/big_cracked_3",
    "minecraft:underwater_ruin/big_cracked_8",
];
/// `BIG_WARM_RUINS` (`OceanRuinPieces`).
const BIG_WARM_RUINS: [&str; 4] = [
    "minecraft:underwater_ruin/big_warm_4",
    "minecraft:underwater_ruin/big_warm_5",
    "minecraft:underwater_ruin/big_warm_6",
    "minecraft:underwater_ruin/big_warm_7",
];

/// `archyRuleProcessor` (`OceanRuinPieces`): sand/gravel →
/// suspicious variant capped at 5, with `AppendLoot`.
fn archy_rule_processor(candidate: &str, replacement: &str, loot_table: &str) -> Processor {
    Processor::Capped(Box::new(CappedProcessor {
        delegate: Box::new(Processor::Rule(RuleProcessor {
            rules: vec![ProcessorRule {
                input_predicate: RuleTest::BlockMatch(crate::structure::piece::block(candidate)),
                location_predicate: RuleTest::AlwaysTrue,
                pos_predicate: PosRuleTest::AlwaysTrue,
                output_state: crate::structure::piece::block(replacement).default_state(),
                block_entity_modifier: BlockEntityModifier::AppendLoot {
                    loot_table: loot_table.to_string(),
                },
            }],
        })),
        limit: IntProvider::Constant(5),
    }))
}

fn warm_suspicious_processor() -> Processor {
    archy_rule_processor(
        "minecraft:sand",
        "minecraft:suspicious_sand",
        "minecraft:archaeology/ocean_ruin_warm",
    )
}

fn cold_suspicious_processor() -> Processor {
    archy_rule_processor(
        "minecraft:gravel",
        "minecraft:suspicious_gravel",
        "minecraft:archaeology/ocean_ruin_cold",
    )
}

/// `OceanRuinPieces.OceanRuinPiece` (`OceanRuinPieces`).
pub struct OceanRuinPiece {
    state: PieceState,
    base: TemplatePieceBase,
    integrity: f32,
    is_large: bool,
}

impl OceanRuinPiece {
    /// `OceanRuinPiece(...)` ctor (`OceanRuinPieces`).
    pub fn new(
        templates: &StructureTemplateManager,
        template_location: &str,
        position: BlockPos,
        rotation: Rotation,
        integrity: f32,
        biome_type: Type,
        is_large: bool,
    ) -> Self {
        let settings = make_settings(rotation, integrity, biome_type);
        let template = templates
            .get_or_create(template_location)
            .unwrap_or_else(|e| panic!("{e}"));
        let bounding_box = crate::structure::structures::igloo::shared_template::template_bounding_box(&template, position, &settings);
        let mut state = PieceState::new(0, bounding_box);
        state.set_orientation(Some(Direction::North));
        Self {
            state,
            base: TemplatePieceBase::new(template_location.to_string(), template, settings, position),
            integrity,
            is_large,
        }
    }

    /// `getHeight` (`OceanRuinPieces`): scan down through
    /// air, `FluidTags.WATER` and ice at each column of the footprint and snap
    /// the piece to the average floor when the terrain dips. Lava is none of
    /// those, so it ends the scan.
    fn get_height(&self, pos: BlockPos, level: &dyn StructureLevel, corner: BlockPos) -> i32 {
        let mut new_y = pos.y;
        let mut min_y = 512;
        let top_y = new_y - 1;
        let mut area = 0;
        let min_x = pos.x.min(corner.x);
        let max_x = pos.x.max(corner.x);
        let min_z = pos.z.min(corner.z);
        let max_z = pos.z.max(corner.z);
        for x in min_x..=max_x {
            for z in min_z..=max_z {
                let mut floor_y = pos.y - 1;
                let mut temp_state = level.block_state(BlockPos::new(x, floor_y, z));
                while (temp_state.is_air()
                    || fluid_state_of(temp_state).is_water()
                    || temp_state.is_in_tag("minecraft:ice"))
                    && floor_y > level.min_y() + 1
                {
                    floor_y -= 1;
                    temp_state = level.block_state(BlockPos::new(x, floor_y, z));
                }
                min_y = min_y.min(floor_y);
                if floor_y < top_y - 2 {
                    area += 1;
                }
            }
        }
        let width = (pos.x - corner.x).abs();
        if top_y - min_y > 2 && area > width - 2 {
            new_y = min_y + 1;
        }
        new_y
    }

    /// `handleDataMarker` (`OceanRuinPieces`).
    fn handle_data_marker(
        marker_id: &str,
        position: BlockPos,
        level: &mut dyn StructureLevel,
        random: &mut WorldgenRandom,
        sea_level: i32,
        is_large: bool,
        _chunk_bb: &BoundingBox,
    ) {
        if marker_id == "chest" {
            // `Blocks.CHEST ... setValue(ChestBlock.WATERLOGGED, water)`
            // (`OceanRuinPieces`).
            let waterlogged = fluid_state_of(level.block_state(position)).is_water();
            let chest = crate::structure::piece::block("minecraft:chest")
                .default_state()
                .with_property("waterlogged", if waterlogged { "true" } else { "false" })
                .unwrap_or_else(|| crate::structure::piece::block("minecraft:chest").default_state());
            level.set_block_state(position, chest);
            if level.block_entity(position).is_some() {
                let loot = if is_large {
                    "minecraft:chests/underwater_ruin_big"
                } else {
                    "minecraft:chests/underwater_ruin_small"
                };
                let seed = random.next_long();
                level.set_loot_block_entity(position, loot, seed);
            }
        } else if marker_id == "drowned" {
            // `Drowned drowned = EntityTypes.DROWNED.create(...)`
            // (`OceanRuinPieces`), then
            // `setPersistenceRequired`, `snapTo(position, 0, 0)`,
            // `finalizeSpawn(level, level.getCurrentDifficultyAt(position),
            // STRUCTURE, null)`, `addFreshEntityWithPassengers`, and the
            // marker cell cleared to air (above sea level) or water.
            let mut seed_nbt = mc_nbt::Compound::new();
            seed_nbt.insert("PersistenceRequired", mc_nbt::Tag::Byte(1));
            // `snapTo(BlockPos, 0, 0)` (`Entity`) is
            // `Vec3.atBottomCenterOf` (`Vec3`): +0.5 on X and Z.
            // `Drowned.finalizeSpawn` is the full `Zombie` chain with `Drowned`'s equipment rolls and, for a trident,
            // the zombie nautilus jockey; its `FOLLOW_RANGE` base is `Zombie`'s 35.
            let finalized = finalize_structure_entity(level, "minecraft:drowned", position, seed_nbt);
            finalized.add_to(
                level,
                "minecraft:drowned",
                position.x as f64 + 0.5,
                position.y as f64,
                position.z as f64 + 0.5,
            );
            // `if (position.getY() > level.getSeaLevel()) AIR else WATER`
            // (`OceanRuinPieces`).
            let st = if position.y > sea_level {
                BlockState::AIR
            } else {
                crate::structure::piece::block("minecraft:water").default_state()
            };
            level.set_block_state(position, st);
        }
    }
}

/// `makeSettings` (`OceanRuinPieces`).
fn make_settings(rotation: Rotation, integrity: f32, biome_type: Type) -> StructurePlaceSettings {
    let mut settings = StructurePlaceSettings::default();
    settings.rotation = rotation;
    settings.mirror = Mirror::None;
    settings.processors.push(Processor::BlockRot(BlockRotProcessor {
        rottable_blocks: None,
        integrity,
    }));
    settings.processors.push(Processor::BlockIgnore(BlockIgnoreProcessor {
        blocks: vec![
            "minecraft:structure_block".to_string(),
            "minecraft:air".to_string(),
        ],
    }));
    settings.processors.push(if biome_type == Type::Cold {
        cold_suspicious_processor()
    } else {
        warm_suspicious_processor()
    });
    settings.liquid_settings = LiquidSettings::ApplyWaterlogging;
    settings
}

/// `getSmallWarmRuin`/`getBigWarmRuin` (`OceanRuinPieces`).
fn pick(random: &mut WorldgenRandom, list: &[&'static str]) -> &'static str {
    list[random.next_int_bound(list.len() as i32) as usize]
}

/// `addPieces` (`OceanRuinPieces`).
pub fn add_pieces(
    templates: &StructureTemplateManager,
    position: BlockPos,
    rotation: Rotation,
    accessor: &mut dyn crate::structure::piece::StructurePieceAccessor,
    random: &mut WorldgenRandom,
    large_probability: f32,
    cluster_probability: f32,
    biome_temp: Type,
) {
    let is_large = random.next_float() <= large_probability;
    let base_integrity = if is_large { 0.9 } else { 0.8 };
    add_piece(
        templates,
        position,
        rotation,
        accessor,
        random,
        biome_temp,
        is_large,
        base_integrity,
    );
    if is_large && random.next_float() <= cluster_probability {
        add_cluster_ruins(templates, random, rotation, position, biome_temp, accessor);
    }
}

/// `addClusterRuins` (`OceanRuinPieces`).
fn add_cluster_ruins(
    templates: &StructureTemplateManager,
    random: &mut WorldgenRandom,
    rotation: Rotation,
    p: BlockPos,
    biome_temp: Type,
    accessor: &mut dyn crate::structure::piece::StructurePieceAccessor,
) {
    let parent_pos = BlockPos::new(p.x, 90, p.z);
    let parent_corner = offset(
        transform(BlockPos::new(15, 0, 15), Mirror::None, rotation, BlockPos::ZERO),
        parent_pos.x,
        parent_pos.y,
        parent_pos.z,
    );
    let parent_bb = BoundingBox::from_corners(parent_pos, parent_corner);
    let parent_bottom_left = BlockPos::new(
        parent_pos.x.min(parent_corner.x),
        parent_pos.y,
        parent_pos.z.min(parent_corner.z),
    );
    let mut all_positions = all_positions(random, parent_bottom_left);
    let ruins = crate::structure::structures::igloo::shared_scattered::wrng_between(random, 4, 8);
    for _ in 0..ruins {
        if all_positions.is_empty() {
            break;
        }
        let idx = random.next_int_bound(all_positions.len() as i32) as usize;
        let pos = all_positions.remove(idx);
        let next_rotation = Rotation::ALL[random.next_int_bound(4) as usize];
        let next_corner = offset(
            transform(BlockPos::new(5, 0, 6), Mirror::None, next_rotation, BlockPos::ZERO),
            pos.x,
            pos.y,
            pos.z,
        );
        let next_bb = BoundingBox::from_corners(pos, next_corner);
        if !next_bb.intersects(&parent_bb) {
            add_piece(
                templates,
                pos,
                next_rotation,
                accessor,
                random,
                biome_temp,
                false,
                0.8,
            );
        }
    }
}

/// `allPositions` (`OceanRuinPieces`).
fn all_positions(random: &mut WorldgenRandom, origin: BlockPos) -> Vec<BlockPos> {
    let mut positions = Vec::with_capacity(8);
    let mut r = |lo: i32, hi: i32| crate::structure::structures::igloo::shared_scattered::wrng_between(random, lo, hi);
    positions.push(offset(
        origin,
        -16 + r(1, 8),
        0,
        16 + r(1, 7),
    ));
    positions.push(offset(origin, -16 + r(1, 8), 0, r(1, 7)));
    positions.push(offset(origin, -16 + r(1, 8), 0, -16 + r(4, 8)));
    positions.push(offset(origin, r(1, 7), 0, 16 + r(1, 7)));
    positions.push(offset(origin, r(1, 7), 0, -16 + r(4, 6)));
    positions.push(offset(origin, 16 + r(1, 7), 0, 16 + r(3, 8)));
    positions.push(offset(origin, 16 + r(1, 7), 0, r(1, 7)));
    positions.push(offset(origin, 16 + r(1, 7), 0, -16 + r(4, 8)));
    positions
}

/// `addPiece` (`OceanRuinPieces`).
#[allow(clippy::too_many_arguments)]
fn add_piece(
    templates: &StructureTemplateManager,
    position: BlockPos,
    rotation: Rotation,
    accessor: &mut dyn crate::structure::piece::StructurePieceAccessor,
    random: &mut WorldgenRandom,
    biome_temp: Type,
    is_large: bool,
    base_integrity: f32,
) {
    match biome_temp {
        Type::Warm => {
            let location = if is_large {
                pick(random, &BIG_WARM_RUINS)
            } else {
                pick(random, &WARM_RUINS)
            };
            accessor.add_piece(Box::new(OceanRuinPiece::new(
                templates,
                location,
                position,
                rotation,
                base_integrity,
                biome_temp,
                is_large,
            )));
        }
        Type::Cold => {
            let bricks = if is_large { &BIG_RUINS_BRICK[..] } else { &RUINS_BRICK[..] };
            let cracked = if is_large { &BIG_RUINS_CRACKED[..] } else { &RUINS_CRACKED[..] };
            let mossy = if is_large { &BIG_RUINS_MOSSY[..] } else { &RUINS_MOSSY[..] };
            let idx = random.next_int_bound(bricks.len() as i32) as usize;
            accessor.add_piece(Box::new(OceanRuinPiece::new(
                templates, bricks[idx], position, rotation, base_integrity, biome_temp, is_large,
            )));
            accessor.add_piece(Box::new(OceanRuinPiece::new(
                templates, cracked[idx], position, rotation, 0.7, biome_temp, is_large,
            )));
            accessor.add_piece(Box::new(OceanRuinPiece::new(
                templates, mossy[idx], position, rotation, 0.5, biome_temp, is_large,
            )));
        }
    }
}

impl StructurePiece for OceanRuinPiece {
    fn state(&self) -> &PieceState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut PieceState {
        &mut self.state
    }

    /// `StructurePieceType.OCEAN_RUIN`.
    fn get_type_name(&self) -> &'static str {
        "ORP"
    }

    /// `OceanRuinPiece.postProcess` (`OceanRuinPieces`): snap the
    /// template's Y to the ocean floor at its min corner, then to the footprint
    /// floor.
    fn post_process(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn crate::structure::ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        reference_pos: BlockPos,
    ) {
        let p = self.base.template_position.get();
        let height = level.height(HeightmapType::OceanFloorWg, p.x, p.z);
        self.base.template_position.set(BlockPos::new(p.x, height, p.z));
        let (size_x, _, size_z) = self.base.template.size();
        let corner = offset(
            transform(
                BlockPos::new(size_x - 1, 0, size_z - 1),
                Mirror::None,
                self.base.place_settings.borrow().rotation,
                BlockPos::ZERO,
            ),
            self.base.template_position.get().x,
            self.base.template_position.get().y,
            self.base.template_position.get().z,
        );
        let pos = self.base.template_position.get();
        let new_y = self.get_height(pos, level, corner);
        self.base.template_position.set(BlockPos::new(pos.x, new_y, pos.z));
        let sea_level = generator.sea_level();
        let is_large = self.is_large;
        let _ = self.integrity;
        self.base.post_process_template(
            &self.state,
            level,
            random,
            chunk_bb,
            reference_pos,
            move |marker, position, level, random, chunk_bb| {
                OceanRuinPiece::handle_data_marker(marker, position, level, random, sea_level, is_large, chunk_bb)
            },
        );
    }
}

/// `OceanRuinStructure` (`OceanRuinStructure`).
pub struct OceanRuinStructure {
    pub biome_temp: Type,
    pub large_probability: f32,
    pub cluster_probability: f32,
}

impl OceanRuinStructure {
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let biome_temp = v
            .get("biome_temp")
            .and_then(Value::as_str)
            .and_then(Type::from_name)
            .ok_or("ocean_ruin without a valid `biome_temp`")?;
        Ok(Self {
            biome_temp,
            large_probability: v.get("large_probability").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            cluster_probability: v
                .get("cluster_probability")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32,
        })
    }
}

impl StructureBehavior for OceanRuinStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:ocean_ruin"
    }

    /// `OceanRuinStructure.findGenerationPoint`
    /// (`OceanRuinStructure`): `onTopOfChunkCenter(OCEAN_FLOOR_WG)`,
    /// random rotation, then `OceanRuinPieces.addPieces`.
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        on_top_of_chunk_center(ctx, HeightmapType::OceanFloorWg, rs, move |builder, _rs| {
            let offset_pos = BlockPos::new(ctx.chunk_pos.x << 4, 90, ctx.chunk_pos.z << 4);
            let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
            add_pieces(
                ctx.templates,
                offset_pos,
                rotation,
                builder,
                random,
                self.large_probability,
                self.cluster_probability,
                self.biome_temp,
            );
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::test_support::TestLevel;
    use mc_random::{RandomSource, WorldgenRandom};

    fn piece() -> OceanRuinPiece {
        let templates = StructureTemplateManager::new();
        OceanRuinPiece::new(&templates, "beichen_probe:nonexistent", BlockPos::new(0, 64, 0), Rotation::None, 0.9, Type::Warm, false)
    }

    /// `OceanRuinPiece.getHeight` (`OceanRuinPieces`) keeps scanning only through air,
    /// `FluidTags.WATER` and ice: a lava cell is none of those, so the floor is the lava surface.
    #[test]
    fn the_floor_scan_stops_on_lava() {
        let mut level = TestLevel::new(1);
        let lava = crate::structure::piece::block("minecraft:lava").default_state();
        level.put(BlockPos::new(0, 39, 0), lava);
        let pos = BlockPos::new(0, 64, 0);
        assert_eq!(piece().get_height(pos, &level, pos), 40, "newY = minY + 1 with minY the lava cell");
    }

    /// `handleDataMarker` (`OceanRuinPieces`): `WATERLOGGED = fluid.is(FluidTags.WATER)`.
    #[test]
    fn a_chest_marker_over_lava_is_not_waterlogged() {
        let mut level = TestLevel::new(2);
        let marker = BlockPos::new(3, 40, 3);
        level.put(marker, crate::structure::piece::block("minecraft:lava").default_state());
        let mut random = WorldgenRandom::new(RandomSource::create(9));
        OceanRuinPiece::handle_data_marker("chest", marker, &mut level, &mut random, 63, false, &BoundingBox::infinite());
        let chest = level.block_state(marker);
        assert!(crate::feature::blocks::is_block(chest, "minecraft:chest"));
        assert_eq!(chest.property("waterlogged"), Some("false"));
    }

    /// The same marker over water is waterlogged.
    #[test]
    fn a_chest_marker_in_water_is_waterlogged() {
        let mut level = TestLevel::new(2);
        let marker = BlockPos::new(3, 40, 3);
        level.put(marker, crate::structure::piece::block("minecraft:water").default_state());
        let mut random = WorldgenRandom::new(RandomSource::create(9));
        OceanRuinPiece::handle_data_marker("chest", marker, &mut level, &mut random, 63, false, &BoundingBox::infinite());
        assert_eq!(level.block_state(marker).property("waterlogged"), Some("true"));
    }

    /// `OceanRuinPieces`: the drowned is finalized (the `Zombie` chain, `FOLLOW_RANGE` 35, persistence
    /// required) and the marker becomes water below sea level.
    #[test]
    fn the_drowned_marker_spawns_a_finalized_drowned() {
        let mut level = TestLevel::new(3);
        let marker = BlockPos::new(3, 40, 3);
        let mut random = WorldgenRandom::new(RandomSource::create(9));
        OceanRuinPiece::handle_data_marker("drowned", marker, &mut level, &mut random, 63, false, &BoundingBox::infinite());
        let (ty, x, y, z, nbt) = &level.entities[0];
        // A trident drowned may ride a nautilus: either way the drowned is the entity or its passenger.
        let drowned = if ty == "minecraft:drowned" {
            nbt.clone().unwrap()
        } else {
            nbt.as_ref().unwrap().get_list("Passengers").unwrap().iter().next().unwrap().as_compound().unwrap().clone()
        };
        assert_eq!((*x, *y, *z), (3.5, 40.0, 3.5));
        assert_eq!(drowned.get_byte("PersistenceRequired"), Some(1));
        let follow = drowned.get_list("attributes").unwrap().iter().next().unwrap().as_compound().unwrap().clone();
        assert_eq!(follow.get_double("base"), Some(35.0));
        assert!(crate::feature::blocks::is_block(level.block_state(marker), "minecraft:water"));
    }
}
