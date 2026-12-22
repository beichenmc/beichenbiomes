//! `JigsawStructure`
//! (179 lines): the data-driven jigsaw structure type. Every vanilla structure
//! whose JSON `type` is `minecraft:jigsaw` is an instance of this class —
//! villages, pillager outposts, ancient cities, bastions, trail ruins, trial
//! chambers, ocean ruins' ... no: those five dedicated modules document their
//! pools; the class itself only carries the config below.
//!
//! `JigsawStructure` has no `afterPlace` override and no
//! `PostPlacementProcessor` field in 26.1.2 (`Structure.afterPlace` is
//! overridden only by `DesertPyramidStructure` and `WoodlandMansionStructure`),
//! so the base no-op applies.

use mc_data::math::BlockPos;
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::jigsaw::{add_pieces, DimensionPadding, PoolAliasBinding};
use crate::structure::piece::Rotation;
use crate::structure::pool::LiquidSettings;
use crate::structure::registry::StructureRegistry;
use crate::structure::{
    GenerationContext, GenerationStub, HeightmapType, StructureBehavior, StructureSettings,
};

/// `JigsawStructure.DEFAULT_DIMENSION_PADDING` (`JigsawStructure`).
pub const DEFAULT_DIMENSION_PADDING: DimensionPadding = DimensionPadding { bottom: 0, top: 0 };
/// `JigsawStructure.DEFAULT_LIQUID_SETTINGS` (`JigsawStructure`):
/// `LiquidSettings.APPLY_WATERLOGGING`.
pub const DEFAULT_LIQUID_SETTINGS: LiquidSettings = LiquidSettings::ApplyWaterlogging;
/// `JigsawStructure.MAX_TOTAL_STRUCTURE_RANGE` (`JigsawStructure`).
pub const MAX_TOTAL_STRUCTURE_RANGE: i32 = 128;
/// `JigsawStructure.MIN_DEPTH` / `MAX_DEPTH` (`JigsawStructure`).
pub const MIN_DEPTH: i32 = 0;
pub const MAX_DEPTH: i32 = 20;
/// `DimensionType.Y_SIZE` (`DimensionType`):
/// `(1 << BlockPos.PACKED_Y_LENGTH) - 32` = `(1 << 12) - 32`.
const Y_SIZE: i32 = (1 << 12) - 32;

/// `JigsawStructure.MaxDistance` (`JigsawStructure`): the
/// horizontal/vertical range pieces may reach from the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxDistance {
    pub horizontal: i32,
    pub vertical: i32,
}

impl MaxDistance {
    pub fn new(value: i32) -> Self {
        Self {
            horizontal: value,
            vertical: value,
        }
    }

    /// `MaxDistance.CODEC` (`JigsawStructure`): either a single
    /// int for both axes or `{"horizontal": 1..=128, "vertical": 1..=384}`.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        if let Some(value) = v.as_i64() {
            let value = value as i32;
            if !(1..=MAX_TOTAL_STRUCTURE_RANGE).contains(&value) {
                return Err(format!("max_distance_from_center {value} out of range"));
            }
            return Ok(Self::new(value));
        }
        let horizontal = v
            .get("horizontal")
            .and_then(Value::as_i64)
            .ok_or_else(|| format!("max_distance_from_center without `horizontal`: {v}"))?
            as i32;
        if !(1..=MAX_TOTAL_STRUCTURE_RANGE).contains(&horizontal) {
            return Err(format!(
                "max_distance_from_center.horizontal {horizontal} out of range"
            ));
        }
        let vertical = match v.get("vertical") {
            None => Y_SIZE,
            Some(inner) => {
                let value = inner
                    .as_i64()
                    .ok_or_else(|| format!("max_distance_from_center.vertical not an int: {v}"))?
                    as i32;
                if !(1..=Y_SIZE).contains(&value) {
                    return Err(format!(
                        "max_distance_from_center.vertical {value} out of range"
                    ));
                }
                value
            }
        };
        Ok(Self {
            horizontal,
            vertical,
        })
    }
}

/// `JigsawStructure` (`JigsawStructure`).
pub struct JigsawStructure {
    pub settings: StructureSettings,
    /// `start_pool` (`JigsawStructure`): a `worldgen/template_pool` id.
    pub start_pool: String,
    /// `start_jigsaw_name` (`JigsawStructure`).
    pub start_jigsaw_name: Option<String>,
    /// `size` (`JigsawStructure`): the maximum depth, 0..=20.
    pub max_depth: i32,
    /// `start_height` (`JigsawStructure`).
    pub start_height: crate::feature::providers::HeightProvider,
    /// `use_expansion_hack` (`JigsawStructure`).
    pub use_expansion_hack: bool,
    /// `project_start_to_heightmap` (`JigsawStructure`).
    pub project_start_to_heightmap: Option<HeightmapType>,
    /// `max_distance_from_center` (`JigsawStructure`).
    pub max_distance_from_center: MaxDistance,
    /// `pool_aliases` (`JigsawStructure`).
    pub pool_aliases: Vec<PoolAliasBinding>,
    /// `dimension_padding` (`JigsawStructure`).
    pub dimension_padding: DimensionPadding,
    /// `liquid_settings` (`JigsawStructure`).
    pub liquid_settings: LiquidSettings,
}

impl JigsawStructure {
    /// `JigsawStructure.CODEC` (`JigsawStructure`) plus the
    /// `verifyRange` validation (`JigsawStructure`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let settings = StructureSettings::from_json(v)?;
        let start_pool = v
            .get("start_pool")
            .and_then(Value::as_str)
            .ok_or("jigsaw structure without `start_pool`")?
            .to_string();
        let start_jigsaw_name = v
            .get("start_jigsaw_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let max_depth = v
            .get("size")
            .and_then(Value::as_i64)
            .ok_or("jigsaw structure without `size`")? as i32;
        if !(MIN_DEPTH..=MAX_DEPTH).contains(&max_depth) {
            return Err(format!("jigsaw structure `size` {max_depth} out of range"));
        }
        let start_height = crate::feature::providers::HeightProvider::parse(
            v.get("start_height")
                .ok_or("jigsaw structure without `start_height`")?,
        )
        .map_err(|why| format!("jigsaw structure `start_height`: {why}"))?;
        let use_expansion_hack = v
            .get("use_expansion_hack")
            .and_then(Value::as_bool)
            .ok_or("jigsaw structure without `use_expansion_hack`")?;
        let project_start_to_heightmap = match v.get("project_start_to_heightmap") {
            None => None,
            Some(inner) => Some(
                inner
                    .as_str()
                    .and_then(HeightmapType::from_name)
                    .ok_or("jigsaw structure with bad `project_start_to_heightmap`")?,
            ),
        };
        let max_distance_from_center = MaxDistance::from_json(
            v.get("max_distance_from_center")
                .ok_or("jigsaw structure without `max_distance_from_center`")?,
        )?;
        let pool_aliases = match v.get("pool_aliases") {
            None => Vec::new(),
            Some(inner) => inner
                .as_array()
                .ok_or("jigsaw structure `pool_aliases` is not a list")?
                .iter()
                .map(PoolAliasBinding::from_json)
                .collect::<Result<Vec<_>, _>>()?,
        };
        let dimension_padding = DimensionPadding::from_json(v.get("dimension_padding"))
            .map_err(|e| format!("jigsaw structure: {e}"))?;
        let liquid_settings = match v.get("liquid_settings") {
            None => DEFAULT_LIQUID_SETTINGS,
            Some(inner) => inner
                .as_str()
                .and_then(LiquidSettings::from_name)
                .ok_or("jigsaw structure with bad `liquid_settings`")?,
        };
        // `JigsawStructure.verifyRange` (`JigsawStructure`).
        let edge_needed = match settings.terrain_adaptation {
            crate::structure::TerrainAdjustment::None => 0,
            _ => 12,
        };
        if max_distance_from_center.horizontal + edge_needed > MAX_TOTAL_STRUCTURE_RANGE {
            return Err(
                "Horizontal structure size including terrain adaptation must not exceed 128"
                    .to_string(),
            );
        }
        Ok(Self {
            settings,
            start_pool,
            start_jigsaw_name,
            max_depth,
            start_height,
            use_expansion_hack,
            project_start_to_heightmap,
            max_distance_from_center,
            pool_aliases,
            dimension_padding,
            liquid_settings,
        })
    }
}

impl StructureBehavior for JigsawStructure {
    fn type_id(&self) -> &'static str {
        "minecraft:jigsaw"
    }

    /// `JigsawStructure.findGenerationPoint` (`JigsawStructure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut mc_random::WorldgenRandom,
        rs: &'a mut RandomState,
    ) -> Option<GenerationStub<'a>> {
        let chunk_pos = ctx.chunk_pos;
        // `new WorldGenerationContext(chunkGenerator, heightAccessor)`
        // (`WorldGenerationContext`): the generator's extent clamped
        // to the level's.
        let min_gen_y = ctx.height_accessor.min_y().max(ctx.chunk_generator.min_y());
        let gen_depth = ctx
            .height_accessor
            .height()
            .min(ctx.chunk_generator.gen_depth());
        let height = {
            // `this.startHeight.sample(context.random(), new WorldGenerationContext(...))`
            // (`JigsawStructure`); `HeightProvider::sample` takes the
            // shared `feature::Rng` surface (`WrngAdapter`, see
            // `structures/shared_scattered.rs`).
            let mut wrng =
                crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
            self.start_height.sample(&mut wrng, min_gen_y, gen_depth, ctx.chunk_generator.sea_level())
        };
        let start_pos = BlockPos::new(chunk_pos.x << 4, height, chunk_pos.z << 4);
        // `Rotation.getRandom(random)` (`JigsawPlacement`).
        let rotation = Rotation::ALL[random.next_int_bound(4) as usize];
        let registry: &StructureRegistry = ctx.structures;
        add_pieces(
            registry,
            ctx,
            &self.start_pool,
            start_pos,
            self.start_jigsaw_name.as_deref(),
            self.max_depth,
            self.use_expansion_hack,
            self.project_start_to_heightmap,
            self.max_distance_from_center,
            self.dimension_padding,
            self.liquid_settings,
            &self.pool_aliases,
            rotation,
            random,
            rs,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::climate::Sampler;
    use crate::random_state::RandomState;
    use crate::structure::column::NoiseChunkGenerator;
    use crate::structure::registry::global;
    use crate::structure::set::RingPositions;
    use crate::structure::{generate_start, GenerationContext, HeightAccessor, StructureRef};
    use crate::structure::BoundingBox;
    use mc_data::math::ChunkPos;

    /// `minecraft:village/plains` produces a non-empty jigsaw piece set at a
    /// fixed chunk and seed, through `JigsawStructure` + `generate_start`
    /// (the vanilla `Structure.generate` path, biome check included).
    #[test]
    fn village_plains_start_has_pieces() {
        const SEED: i64 = 20260930;
        let registry = global();
        let generator = NoiseChunkGenerator::from_preset("overworld");
        let mut rs = RandomState::create("minecraft:overworld", SEED);
        let height_accessor = HeightAccessor::new(-64, 384);
        let entry = registry
            .structure("minecraft:village_plains")
            .expect("village_plains structure");
        let biomes = entry.settings.biomes.clone();
        // `minecraft:villages` places the five village types on one grid
        // (`worldgen/structure_set/villages.json`); the plains type only
        // survives the biome check in plains-like biomes.
        let set = registry.set("minecraft:villages").expect("villages set");
        let rings = RingPositions::default();

        let mut found: Option<(ChunkPos, usize)> = None;
        let mut candidates = 0;
        for cx in 0..256 {
            for cz in 0..256 {
                if !set
                    .placement
                    .is_placement_chunk(&rings, &set.id, SEED, cx, cz)
                {
                    continue;
                }
                let chunk_pos = ChunkPos::new(cx, cz);
                let sampler = Sampler::from_router(rs.router());
                let ctx = GenerationContext {
                    chunk_generator: &generator,
                    biome_source: &generator.biome_source,
                    sampler: &sampler,
                    templates: &registry.templates,
                    structures: registry,
                    seed: SEED,
                    chunk_pos,
                    height_accessor,
                    valid_biome: &|b: u16| biomes.contains(&b),
                };
                // Cheap pre-filter only: the vanilla biome check runs on the
                // stub position, so this only skips chunks that cannot pass.
                let center_biome =
                    ctx.biome_at_quart(((cx << 4) + 8) >> 2, 16, ((cz << 4) + 8) >> 2);
                if !biomes.contains(&center_biome) {
                    continue;
                }
                candidates += 1;
                let structure_ref = StructureRef {
                    id: entry.id.clone(),
                    terrain_adaptation: entry.terrain_adaptation(),
                };
                let start = generate_start(
                    &structure_ref,
                    entry.behavior.as_ref(),
                    SEED,
                    chunk_pos,
                    0,
                    &ctx,
                    &mut rs,
                );
                if start.is_valid() {
                    let pieces = start.piece_container.pieces().len();
                    found = Some((chunk_pos, pieces));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let (chunk_pos, pieces) = found.expect("a village/plains start within 256x256 chunks");
        println!(
            "village/plains start at chunk ({}, {}) seed {SEED}: {pieces} pieces \
             ({candidates} assembly candidates)",
            chunk_pos.x, chunk_pos.z
        );
        assert!(pieces > 0, "village/plains start must have pieces");
    }

    /// Differential gate on this port's own file: `JigsawPlacement` must
    /// reproduce the vanilla oracle's starts (piece count and bounding box)
    /// for the jigsaw structures committed in
    /// `tests/fixtures/structure-starts-20260930.json`
    /// (seed `20260930`, chunks `-32..=31`).
    ///
    /// This exercises the placer's random consumption, free-space geometry,
    /// junction placement, `use_expansion_hack` (villages), `dimension_padding`
    /// + `pool_aliases` + `liquid_settings` (trial chambers) and
    /// `start_height` sampling.
    #[test]
    fn jigsaw_starts_match_vanilla_fixture() {
        const SEED: i64 = 20260930;
        const FIXTURE: &str =
            include_str!("../../../tests/fixtures/structure-starts-20260930.json");
        let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture JSON");
        let rows = fixture["starts"].as_array().expect("starts");
        let registry = global();
        let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
        let height_accessor = HeightAccessor::new(-64, 384);

        let mut checked = 0usize;
        for row in rows {
            let structure_id = row["structure"].as_str().expect("structure");
            let entry = registry.structure(structure_id).expect("structure entry");
            if entry.behavior.type_id() != "minecraft:jigsaw" {
                continue;
            }
            let chunk = row["chunk"].as_array().expect("chunk");
            let chunk_pos = ChunkPos::new(
                chunk[0].as_i64().unwrap() as i32,
                chunk[1].as_i64().unwrap() as i32,
            );
            let expected_pieces = row["pieces"].as_u64().unwrap() as usize;
            let bb = row["bb"].as_array().unwrap();
            let expected_bb = BoundingBox::new(
                bb[0].as_i64().unwrap() as i32,
                bb[1].as_i64().unwrap() as i32,
                bb[2].as_i64().unwrap() as i32,
                bb[3].as_i64().unwrap() as i32,
                bb[4].as_i64().unwrap() as i32,
                bb[5].as_i64().unwrap() as i32,
            );

            // A fresh `RandomState` per start: its caches are keyed by
            // seed/params, so this is independent of call order.
            let mut rs = RandomState::create("minecraft:overworld", SEED);
            let biomes = entry.settings.biomes.clone();
            let sampler = Sampler::from_router(rs.router());
            let ctx = GenerationContext {
                chunk_generator: &generator,
                biome_source: &generator.biome_source,
                sampler: &sampler,
                templates: &registry.templates,
                structures: registry,
                seed: SEED,
                chunk_pos,
                height_accessor,
                valid_biome: &|b: u16| biomes.contains(&b),
            };
            let structure_ref = StructureRef {
                id: entry.id.clone(),
                terrain_adaptation: entry.terrain_adaptation(),
            };
            let start = generate_start(
                &structure_ref,
                entry.behavior.as_ref(),
                SEED,
                chunk_pos,
                0,
                &ctx,
                &mut rs,
            );
            assert!(
                start.is_valid(),
                "{structure_id} at {chunk_pos:?} did not generate"
            );
            assert_eq!(
                start.piece_container.pieces().len(),
                expected_pieces,
                "{structure_id} at {chunk_pos:?}: piece count"
            );
            assert_eq!(
                start.get_bounding_box(),
                expected_bb,
                "{structure_id} at {chunk_pos:?}: bounding box"
            );
            checked += 1;
        }
        println!("{checked} jigsaw starts match the vanilla fixture");
        assert!(checked >= 4, "expected several jigsaw starts in the fixture");
    }
}
