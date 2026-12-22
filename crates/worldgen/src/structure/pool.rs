//! `pools**` (1710 lines):
//! structure template pools, their elements, and `JigsawJunction`.
//!
//! Java lets a `WorldgenRandom` flow into `RandomSource` parameters; Rust
//! can't. Every structure-placement caller passes the piece's
//! `mc_random::WorldgenRandom` (the decoration random that
//! `StructureStart.placeInChunk` hands to `postProcess`,
//! `ChunkGenerator`). Its `nextInt`/`nextBoolean`/`nextLong` are
//! `BitRandomSource`'s over counted `next(bits)` (`WorldgenRandom`),
//! so a `WrngAdapter` (`shared_scattered.rs`) carries those semantics into
//! `feature::Rng`-typed callees (`PlacedFeature.place`, `placeInWorld`).

use std::sync::Arc;

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::structure::piece::{Direction, Rotation};
use crate::structure::processor::{Processor, StructureProcessorList};
use crate::structure::template::{JointType, StructureBlockInfo, StructureTemplate};
/// The `StructureTemplate.JigsawBlockInfo` view (`StructureTemplate`),
/// re-exported here because `pool.rs` owns the pool-element API that exposes it
/// (the scaffold declared it in this module).
pub use crate::structure::template::JigsawBlockInfo;
use crate::structure::{BoundingBox, StructureLevel};

/// The ROLLABLE `minecraft:jigsaw` block state `FeaturePoolElement` hands out
/// per feature element during jigsaw placement — resolved once.
static JIGSAW_DOWN_SOUTH: std::sync::LazyLock<BlockState> = std::sync::LazyLock::new(|| {
    Block::from_name("minecraft:jigsaw")
        .expect("jigsaw block")
        .default_state()
        .with_property("orientation", "down_south")
        .expect("jigsaw orientation")
});

/// `StructureTemplatePool.Projection` (`StructureTemplatePool`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Projection {
    TerrainMatching,
    Rigid,
}

impl Projection {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "terrain_matching" => Self::TerrainMatching,
            "rigid" => Self::Rigid,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::TerrainMatching => "terrain_matching",
            Self::Rigid => "rigid",
        }
    }

    /// `Projection.processors` (`StructureTemplatePool`):
    /// `TERRAIN_MATCHING` carries `GravityProcessor(WORLD_SURFACE_WG, -1)`,
    /// `RIGID` is empty.
    pub fn processors(self) -> Vec<Processor> {
        match self {
            Self::TerrainMatching => vec![Processor::Gravity(
                crate::structure::processor::GravityProcessor {
                    heightmap: crate::structure::HeightmapType::WorldSurfaceWg,
                    offset: -1,
                },
            )],
            Self::Rigid => Vec::new(),
        }
    }
}

/// `LiquidSettings` (`LiquidSettings`): `ignore_waterlogging` /
/// `apply_waterlogging`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiquidSettings {
    IgnoreWaterlogging,
    ApplyWaterlogging,
}

impl LiquidSettings {
    /// `LiquidSettings.CODEC` (`LiquidSettings`).
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "ignore_waterlogging" => Self::IgnoreWaterlogging,
            "apply_waterlogging" => Self::ApplyWaterlogging,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::IgnoreWaterlogging => "ignore_waterlogging",
            Self::ApplyWaterlogging => "apply_waterlogging",
        }
    }
}

/// `StructurePoolElement.ProcessorSettings` (`StructurePoolElement`,
/// `StructureProcessorType.LIST_CODEC`): a processor-list holder — a registry
/// id, an inline `{"processors": [...]}` list, or absent.
#[derive(Clone, Debug)]
pub enum ProcessorSettings {
    Inline(StructureProcessorList),
    Id(String),
    Empty,
}

impl ProcessorSettings {
    /// `StructureProcessorType.LIST_CODEC` (`StructureProcessorType`):
    /// a registry id string or `{"processors": [...]}`.
    pub fn from_json(v: Option<&Value>) -> Result<Self, String> {
        match v {
            None => Ok(Self::Empty),
            Some(Value::String(id)) => Ok(Self::Id(id.clone())),
            Some(obj) => Ok(Self::Inline(StructureProcessorList::from_json(obj)?)),
        }
    }

    /// `Holder<StructureProcessorList>.value().list()`
    /// (`SinglePoolElement`): resolves an id through the calling
    /// world's structure registry (`registry` is the datapack overlay's when
    /// the world carries packs, `RegistryDataLoader`);
    /// absent and unknown ids give the empty list
    /// (`StructurePoolElement`).
    pub fn processors<'a>(
        &'a self,
        registry: &'a crate::structure::registry::StructureRegistry,
    ) -> &'a [Processor] {
        match self {
            Self::Inline(list) => &list.processors,
            Self::Id(id) => registry
                .processor_list(id)
                .map(|list| list.processors.as_slice())
                .unwrap_or(&[]),
            Self::Empty => &[],
        }
    }
}

/// `StructurePoolElement` (`StructurePoolElement`).
#[derive(Clone, Debug)]
pub enum StructurePoolElement {
    /// `SinglePoolElement` (`SinglePoolElement`).
    Single(SinglePoolElement),
    /// `LegacySinglePoolElement` (`LegacySinglePoolElement`).
    LegacySingle(SinglePoolElement),
    /// `ListPoolElement` (`ListPoolElement`).
    List(ListPoolElement),
    /// `FeaturePoolElement` (`FeaturePoolElement`): a placed-feature id or
    /// inline `PlacedFeature` object.
    Feature {
        feature: String,
        inline: Option<Box<crate::feature::placement::PlacedFeature>>,
    },
    /// `EmptyPoolElement` (`EmptyPoolElement`).
    Empty,
}

/// `SinglePoolElement` / `LegacySinglePoolElement`
/// (`SinglePoolElement`).
#[derive(Clone, Debug)]
pub struct SinglePoolElement {
    pub location: String,
    pub processors: ProcessorSettings,
    pub projection: Projection,
    pub override_liquid_settings: Option<LiquidSettings>,
}

/// `ListPoolElement` (`ListPoolElement`).
#[derive(Clone, Debug)]
pub struct ListPoolElement {
    pub elements: Vec<StructurePoolElement>,
    pub projection: Projection,
}

impl StructurePoolElement {
    /// `StructurePoolElement.CODEC` (`StructurePoolElement`)
    /// dispatch on `element_type` (`StructurePoolElementType`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty_raw = v
            .get("element_type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("pool element without `element_type`: {v}"))?;
        let ty = ty_raw.strip_prefix("minecraft:").unwrap_or(ty_raw);
        // `EmptyPoolElement.CODEC` is `MapCodec.unit` (`EmptyPoolElement`):
        // the singleton has no fields at all, so its JSON carries no
        // `projection` and it keeps `TERRAIN_MATCHING`
        // (`EmptyPoolElement`). Every other element type requires one.
        if ty == "empty_pool_element" {
            return Ok(Self::Empty);
        }
        let projection = v
            .get("projection")
            .and_then(Value::as_str)
            .and_then(Projection::from_name)
            .ok_or_else(|| format!("pool element without valid `projection`: {v}"))?;
        // `SinglePoolElement.CODEC` (`SinglePoolElement`).
        let single = |v: &Value| -> Result<SinglePoolElement, String> {
            let location = v
                .get("location")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("single pool element without `location`: {v}"))?;
            let processors = ProcessorSettings::from_json(v.get("processors"))?;
            let override_liquid_settings = match v.get("override_liquid_settings") {
                Some(liquid) => Some(
                    liquid
                        .as_str()
                        .and_then(LiquidSettings::from_name)
                        .ok_or_else(|| format!("bad `override_liquid_settings`: {v}"))?,
                ),
                None => None,
            };
            Ok(SinglePoolElement {
                location: location.to_string(),
                processors,
                projection,
                override_liquid_settings,
            })
        };
        match ty {
            "single_pool_element" => Ok(Self::Single(single(v)?)),
            "legacy_single_pool_element" => Ok(Self::LegacySingle(single(v)?)),
            // `ListPoolElement.CODEC` (`ListPoolElement`).
            "list_pool_element" => {
                let elements = v
                    .get("elements")
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("list pool element without `elements`: {v}"))?
                    .iter()
                    .map(Self::from_json)
                    .collect::<Result<Vec<_>, _>>()?;
                // `ListPoolElement.<init>` throws `IllegalArgumentException`
                // (`ListPoolElement`).
                if elements.is_empty() {
                    return Err("list pool element with empty `elements`".to_string());
                }
                let mut list = ListPoolElement {
                    elements,
                    projection,
                };
                // `ListPoolElement.setProjectionOnEachElement`
                // (`ListPoolElement`).
                for child in &mut list.elements {
                    child.set_projection(projection);
                }
                Ok(Self::List(list))
            }
            // `FeaturePoolElement.CODEC` (`FeaturePoolElement`): accepts a
            // placed-feature registry id or an inline PlacedFeature JSON object.
            "feature_pool_element" => match v.get("feature") {
                Some(Value::String(s)) => {
                    let feature = if s.contains(':') {
                        s.clone()
                    } else {
                        format!("minecraft:{s}")
                    };
                    Ok(Self::Feature {
                        feature,
                        inline: None,
                    })
                }
                Some(obj @ Value::Object(_)) if obj.get("feature").is_some() => {
                    let placed = crate::feature::placement::parse_direct(obj);
                    let label = obj
                        .get("feature")
                        .and_then(Value::as_str)
                        .unwrap_or("<inline>")
                        .to_string();
                    Ok(Self::Feature {
                        feature: label,
                        inline: Some(Box::new(placed)),
                    })
                }
                _ => Err(format!("feature pool element without `feature`: {v}")),
            },
            // `EmptyPoolElement.CODEC` (`EmptyPoolElement`) — handled
            // above, since its unit codec has no `projection` field.
            _ => Err(format!("unknown pool element_type {ty_raw}")),
        }
    }

    /// `StructurePoolElement.setProjection` (`StructurePoolElement`)
    /// / `ListPoolElement.setProjection` (`ListPoolElement`).
    pub fn set_projection(&mut self, projection: Projection) {
        match self {
            Self::Single(e) | Self::LegacySingle(e) => e.projection = projection,
            Self::List(e) => {
                e.projection = projection;
                for child in &mut e.elements {
                    child.set_projection(projection);
                }
            }
            // `FeaturePoolElement` keeps the projection it was constructed
            // with; only `ListPoolElement` propagates
            // (`ListPoolElement`). `EmptyPoolElement` is always
            // TERRAIN_MATCHING (`EmptyPoolElement`).
            Self::Feature { .. } | Self::Empty => {}
        }
    }

    /// `StructurePoolElement.getProjection` (`StructurePoolElement`).
    pub fn get_projection(&self) -> Projection {
        match self {
            Self::Single(e) | Self::LegacySingle(e) => e.projection,
            Self::List(e) => e.projection,
            // `FeaturePoolElement.getProjection` (`FeaturePoolElement`)
            // returns the parsed field; every vanilla pool element JSON that
            // uses it declares `rigid` (verified over the embedded
            // `worldgen/template_pool` assets), so the port pins it.
            Self::Feature { .. } => Projection::Rigid,
            // `EmptyPoolElement.<init>` (`EmptyPoolElement`).
            Self::Empty => Projection::TerrainMatching,
        }
    }

    /// `StructurePoolElement.getGroundLevelDelta` (`StructurePoolElement`):
    /// always 1; no vanilla element overrides it.
    pub fn get_ground_level_delta(&self) -> i32 {
        1
    }

    /// `SinglePoolElement.getTemplate` (`SinglePoolElement`):
    /// `structureTemplateManager.getOrCreate(location)`, so an id no source
    /// has resolves to vanilla's empty template.
    fn template_for(
        &self,
        manager: &crate::structure::StructureTemplateManager,
    ) -> Option<Arc<StructureTemplate>> {
        match self {
            Self::Single(e) | Self::LegacySingle(e) => manager.get_or_create(&e.location).ok(),
            _ => None,
        }
    }

    /// `StructurePoolElement.getSize` (`SinglePoolElement`,
    /// `ListPoolElement`, `FeaturePoolElement`,
    /// `EmptyPoolElement`).
    pub fn get_size(
        &self,
        manager: &crate::structure::StructureTemplateManager,
        rotation: Rotation,
    ) -> (i32, i32, i32) {
        match self {
            Self::Single(_) | Self::LegacySingle(_) => self
                .template_for(manager)
                .map(|t| t.get_size_rotated(rotation))
                .unwrap_or((0, 0, 0)),
            Self::List(e) => {
                let mut size = (0, 0, 0);
                for child in &e.elements {
                    let child_size = child.get_size(manager, rotation);
                    size.0 = size.0.max(child_size.0);
                    size.1 = size.1.max(child_size.1);
                    size.2 = size.2.max(child_size.2);
                }
                size
            }
            // `Vec3i.ZERO` (`FeaturePoolElement`,
            // `EmptyPoolElement`).
            Self::Feature { .. } | Self::Empty => (0, 0, 0),
        }
    }

    /// `StructurePoolElement.getShuffledJigsawBlocks`
    /// (`StructurePoolElement`): `SinglePoolElement` shuffles then
    /// stably sorts by `selection_priority` descending
    /// (`SinglePoolElement`); `ListPoolElement` delegates to its
    /// first element (`ListPoolElement`); `FeaturePoolElement`
    /// returns its synthetic `minecraft:bottom` jigsaw
    /// (`FeaturePoolElement`); `EmptyPoolElement` is empty
    /// (`EmptyPoolElement`).
    pub fn get_shuffled_jigsaw_blocks(
        &self,
        manager: &crate::structure::StructureTemplateManager,
        pos: BlockPos,
        rotation: Rotation,
        random: &mut mc_random::WorldgenRandom,
    ) -> Vec<JigsawBlockInfo> {
        match self {
            Self::Single(_) | Self::LegacySingle(_) => self
                .template_for(manager)
                .map(|template| {
                    let mut jigsaws = template.get_jigsaws(pos, rotation);
                    shuffle(&mut jigsaws, random);
                    // `SinglePoolElement.sortBySelectionPriority`
                    // (`SinglePoolElement`): `sort` is stable, key
                    // is `selectionPriority` descending.
                    jigsaws.sort_by(|a, b| b.selection_priority.cmp(&a.selection_priority));
                    jigsaws
                })
                .unwrap_or_default(),
            Self::List(e) => e
                .elements
                .first()
                .map(|first| first.get_shuffled_jigsaw_blocks(manager, pos, rotation, random))
                .unwrap_or_default(),
            Self::Feature { .. } => {
                // `FeaturePoolElement.getShuffledJigsawBlocks`
                // (`FeaturePoolElement`): one ROLLABLE jigsaw at
                // `pos`, facing DOWN/SOUTH, with a null name
                // (`FeaturePoolElement`), pool `Pools.EMPTY`, target
                // `minecraft:empty`.
                let state = *JIGSAW_DOWN_SOUTH;
                let mut nbt = mc_nbt::Compound::new();
                nbt.put_str("final_state", "minecraft:air");
                nbt.put_str("pool", "minecraft:empty");
                nbt.put_str("target", "minecraft:empty");
                nbt.put_str("joint", "rollable");
                let mut jigsaw = JigsawBlockInfo::of(StructureBlockInfo {
                    pos,
                    state,
                    nbt: Some(Box::new(nbt)),
                });
                jigsaw.name = None;
                vec![jigsaw]
            }
            Self::Empty => Vec::new(),
        }
    }

    /// `StructurePoolElement.getBoundingBox`
    /// (`StructurePoolElement`): `SinglePoolElement` uses the
    /// template's rotated box (`SinglePoolElement`);
    /// `ListPoolElement` encapsulates its non-empty elements
    /// (`ListPoolElement`); `FeaturePoolElement` is the `pos` box
    /// plus the (zero) size (`FeaturePoolElement`);
    /// `EmptyPoolElement` throws — callers filter it first
    /// (`EmptyPoolElement`).
    pub fn get_bounding_box(
        &self,
        manager: &crate::structure::StructureTemplateManager,
        pos: BlockPos,
        rotation: Rotation,
    ) -> BoundingBox {
        match self {
            Self::Single(_) | Self::LegacySingle(_) => {
                let template = self
                    .template_for(manager)
                    .expect("pool element template missing from assets");
                let settings = crate::structure::template::StructurePlaceSettings {
                    rotation,
                    ..Default::default()
                };
                template.get_bounding_box(pos, &settings)
            }
            Self::List(e) => {
                let boxes: Vec<BoundingBox> = e
                    .elements
                    .iter()
                    .filter(|child| !matches!(child, Self::Empty))
                    .map(|child| child.get_bounding_box(manager, pos, rotation))
                    .collect();
                BoundingBox::encapsulating_boxes(boxes.iter())
                    .expect("Unable to calculate boundingbox for ListPoolElement")
            }
            Self::Feature { .. } => {
                let (size_x, size_y, size_z) = self.get_size(manager, rotation);
                BoundingBox::new(
                    pos.x,
                    pos.y,
                    pos.z,
                    pos.x + size_x,
                    pos.y + size_y,
                    pos.z + size_z,
                )
            }
            Self::Empty => panic!("Invalid call to EmptyPoolElement.getBoundingBox, filter me!"),
        }
    }

    /// `StructurePoolElement.place` (`StructurePoolElement`):
    /// `SinglePoolElement.place` (`SinglePoolElement`),
    /// `ListPoolElement.place` (`ListPoolElement`),
    /// `FeaturePoolElement.place` (`FeaturePoolElement`),
    /// `EmptyPoolElement.place` (`EmptyPoolElement`).
    ///
    /// The `handleDataMarker` loop of `SinglePoolElement.place` replays the
    /// base no-op (`StructurePoolElement`), so it is not emitted.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &self,
        manager: &crate::structure::StructureTemplateManager,
        level: &mut dyn StructureLevel,
        generator: &dyn crate::structure::ChunkGeneratorAccess,
        position: BlockPos,
        reference_pos: BlockPos,
        rotation: Rotation,
        chunk_bb: &BoundingBox,
        random: &mut mc_random::WorldgenRandom,
        liquid_settings: LiquidSettings,
        keep_jigsaws: bool,
    ) -> bool {
        // The world's structure registry (`registry` is the overlay's when the
        // level runs with datapack packs; `StructureTemplateManager` and the
        // processor lists are registry entries, `RegistryDataLoader`).
        let data = level.worldgen_data();
        let registry: &crate::structure::registry::StructureRegistry = match data.as_deref() {
            Some(d) => d.structure_registry(),
            None => crate::structure::registry::global(),
        };
        match self {
            Self::Single(e) | Self::LegacySingle(e) => {
                let Some(template) = self.template_for(manager) else {
                    return false;
                };
                let mut settings = e.settings(
                    registry,
                    rotation,
                    *chunk_bb,
                    liquid_settings,
                    keep_jigsaws,
                    matches!(self, Self::LegacySingle(_)),
                );
                // `template.placeInWorld(..., 18)` (`SinglePoolElement`).
                let mut wrng = crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
                template.place_in_world(level, position, reference_pos, &mut settings, &mut wrng, 18)
            }
            // `ListPoolElement.place` (`ListPoolElement`): all
            // elements, first failure aborts.
            Self::List(e) => e.elements.iter().all(|child| {
                child.place(
                    manager,
                    level,
                    generator,
                    position,
                    reference_pos,
                    rotation,
                    chunk_bb,
                    random,
                    liquid_settings,
                    keep_jigsaws,
                )
            }),
            Self::Feature { feature, inline } => {
                let seed = level.seed();
                // W11 data first: `as_feature_level` borrows `level` mutably
                // for the rest of the arm. The overlay's feature registry and
                // climates when the level carries a datapack worldgen set.
                let data = level.worldgen_data();
                let (registry, climates) = match data.as_deref() {
                    Some(d) => (d.feature_registry(), std::sync::Arc::from(d.climates())),
                    None => (
                        crate::feature::registry::registry(),
                        std::sync::Arc::from(crate::biome_source::biome_climates()),
                    ),
                };
                let Some(feature_level) = level.as_feature_level() else {
                    // No feature-write surface on this level: nothing can be
                    // placed. Keep the piece accounting (the piece's bounding
                    // box and junctions were already built during assembly).
                    return true;
                };
                let placed = match inline.as_deref() {
                    Some(p) => p,
                    None => match registry.placed_by_id(feature) {
                        Some(p) => p,
                        None => return false,
                    },
                };
                let worldgen = crate::feature::WorldgenContext {
                    min_y: generator.min_y(),
                    gen_depth: generator.gen_depth(),
                    sea_level: generator.sea_level(),
                    seed,
                    use_legacy_random: false,
                    climates,
                };
                // `FeaturePoolElement.place` (`FeaturePoolElement`) →
                // `PlacedFeature.place(WorldGenLevel, ChunkGenerator, RandomSource, BlockPos)`
                // (`PlacedFeature`).
                let mut wrng = crate::structure::structures::igloo::shared_scattered::WrngAdapter::new(random);
                placed.place(feature_level, &worldgen, registry, &mut wrng, position)
            }
            Self::Empty => true,
        }
    }
}

impl SinglePoolElement {
    /// `SinglePoolElement.getSettings` (`SinglePoolElement`) with
    /// the `LegacySinglePoolElement` override (`LegacySinglePoolElement`).
    fn settings(
        &self,
        registry: &crate::structure::registry::StructureRegistry,
        rotation: Rotation,
        chunk_bb: BoundingBox,
        liquid_settings: LiquidSettings,
        keep_jigsaws: bool,
        legacy: bool,
    ) -> crate::structure::template::StructurePlaceSettings {
        let structure_block = || {
            Processor::BlockIgnore(crate::structure::processor::BlockIgnoreProcessor {
                blocks: vec!["minecraft:structure_block".to_string()],
            })
        };
        let mut settings = crate::structure::template::StructurePlaceSettings {
            bounding_box: Some(chunk_bb),
            rotation,
            known_shape: true,
            ignore_entities: false,
            finalize_entities: true,
            liquid_settings: self.override_liquid_settings.unwrap_or(liquid_settings),
            ..Default::default()
        };
        if legacy {
            // `LegacySinglePoolElement.getSettings`
            // (`LegacySinglePoolElement`): replace STRUCTURE_BLOCK
            // with STRUCTURE_AND_AIR (`popProcessor` removes the instance the
            // super call appended).
            settings.add_processor(structure_block());
            if let Some(index) = settings.processors.iter().position(
                |p| matches!(p, Processor::BlockIgnore(b) if b.blocks == ["minecraft:structure_block"]),
            ) {
                settings.processors.remove(index);
            }
            settings.add_processor(Processor::BlockIgnore(
                crate::structure::processor::BlockIgnoreProcessor {
                    blocks: vec![
                        "minecraft:air".to_string(),
                        "minecraft:structure_block".to_string(),
                    ],
                },
            ));
        } else {
            // `BlockIgnoreProcessor.STRUCTURE_BLOCK`
            // (`BlockIgnoreProcessor`).
            settings.add_processor(structure_block());
        }
        if !keep_jigsaws {
            // `JigsawReplacementProcessor.INSTANCE`
            // (`SinglePoolElement`).
            settings.add_processor(Processor::JigsawReplacement(
                crate::structure::processor::JigsawReplacementProcessor,
            ));
        }
        for processor in self.processors.processors(registry) {
            settings.add_processor(processor.clone());
        }
        for processor in self.projection.processors() {
            settings.add_processor(processor);
        }
        settings
    }
}

/// `Util.shuffle` (`Util`): Fisher–Yates descending,
/// `random.nextInt(i)`.
pub(crate) fn shuffle<T>(list: &mut [T], random: &mut mc_random::WorldgenRandom) {
    for i in (2..=list.len()).rev() {
        let swap_to = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, swap_to);
    }
}

/// `JigsawJunction` (`JigsawJunction`).
#[derive(Clone, Copy, Debug)]
pub struct JigsawJunction {
    pub source_x: i32,
    pub source_ground_y: i32,
    pub source_z: i32,
    pub delta_y: i32,
    pub dest_projection: Projection,
}

/// `PoolElementStructurePiece` view used by `Beardifier.forStructuresInChunk`
/// (`Beardifier`).
pub trait PoolElementInfo {
    fn projection(&self) -> Projection;
    fn ground_level_delta(&self) -> i32;
    fn junctions(&self) -> &[JigsawJunction];
}

/// `StructureTemplatePool` (`StructureTemplatePool`): one
/// `worldgen/template_pool/<id>` file.
#[derive(Debug)]
pub struct StructureTemplatePool {
    pub id: String,
    /// `rawTemplates` (`StructureTemplatePool`): `(weight, element)`.
    pub elements: Vec<(i32, StructurePoolElement)>,
    /// `templates` (`StructureTemplatePool`): `elements` expanded by
    /// weight — values index `elements`.
    pub expanded: Vec<u16>,
    /// `fallback` (`StructureTemplatePool`): pool id, resolved through
    /// the registry at placement time.
    pub fallback: String,
    /// `maxSize` cache (`StructureTemplatePool`).
    max_size: std::sync::atomic::AtomicI32,
}

/// `StructureTemplatePool.SIZE_UNSET` (`StructureTemplatePool`).
const SIZE_UNSET: i32 = i32::MIN;

impl StructureTemplatePool {
    /// `StructureTemplatePool.DIRECT_CODEC` (`StructureTemplatePool`):
    /// `fallback` id + `elements: [{element, weight}]`.
    pub fn from_json(id: &str, v: &Value) -> Result<Self, String> {
        let fallback = v
            .get("fallback")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{id}: template pool without `fallback`"))?;
        let elements_json = v
            .get("elements")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{id}: template pool without `elements`"))?;
        let mut elements: Vec<(i32, StructurePoolElement)> =
            Vec::with_capacity(elements_json.len());
        let mut expanded = Vec::new();
        for entry in elements_json {
            let element = entry
                .get("element")
                .ok_or_else(|| format!("{id}: pool element entry without `element`"))
                .and_then(StructurePoolElement::from_json)
                .map_err(|e| format!("{id}: {e}"))?;
            let weight = entry
                .get("weight")
                .and_then(Value::as_i64)
                .ok_or_else(|| format!("{id}: pool element entry without `weight`"))?
                as i32;
            // `Codec.intRange(1, 150)` (`StructureTemplatePool`).
            if !(1..=150).contains(&weight) {
                return Err(format!("{id}: pool element weight {weight} out of range"));
            }
            let index = u16::try_from(elements.len())
                .map_err(|_| format!("{id}: too many pool elements"))?;
            elements.push((weight, element));
            // `StructureTemplatePool.<init>` (`StructureTemplatePool`):
            // the element is appended `weight` times.
            for _ in 0..weight {
                expanded.push(index);
            }
        }
        Ok(Self {
            id: id.to_string(),
            elements,
            expanded,
            fallback: fallback.to_string(),
            max_size: std::sync::atomic::AtomicI32::new(SIZE_UNSET),
        })
    }

    /// `StructureTemplatePool.getRandomTemplate`
    /// (`StructureTemplatePool`): uniform over the weight-expanded
    /// list; `None` is `EmptyPoolElement.INSTANCE`.
    pub fn get_random_template(
        &self,
        random: &mut mc_random::WorldgenRandom,
    ) -> Option<&StructurePoolElement> {
        if self.expanded.is_empty() {
            None
        } else {
            let index = random.next_int_bound(self.expanded.len() as i32) as usize;
            Some(&self.elements[self.expanded[index] as usize].1)
        }
    }

    /// `StructureTemplatePool.getShuffledTemplates`
    /// (`StructureTemplatePool`): `Util.shuffledCopy` of the
    /// weight-expanded list.
    pub fn get_shuffled_templates(
        &self,
        random: &mut mc_random::WorldgenRandom,
    ) -> Vec<&StructurePoolElement> {
        let mut copy = self.expanded.clone();
        shuffle(&mut copy, random);
        copy.into_iter()
            .map(|i| &self.elements[i as usize].1)
            .collect()
    }

    /// `StructureTemplatePool.size` (`StructureTemplatePool`):
    /// the weight-expanded count.
    pub fn size(&self) -> usize {
        self.expanded.len()
    }

    /// `StructureTemplatePool.getMaxSize`
    /// (`StructureTemplatePool`): the largest Y span of the
    /// non-empty elements at `(0,0,0)` / `Rotation.NONE`, memoized.
    pub fn get_max_size(&self, manager: &crate::structure::StructureTemplateManager) -> i32 {
        let cached = self
            .max_size
            .load(std::sync::atomic::Ordering::Relaxed);
        if cached != SIZE_UNSET {
            return cached;
        }
        let computed = self
            .expanded
            .iter()
            .map(|i| &self.elements[*i as usize].1)
            .filter(|e| !matches!(e, StructurePoolElement::Empty))
            .map(|e| {
                e.get_bounding_box(manager, BlockPos::ZERO, Rotation::None)
                    .y_span()
            })
            .max()
            .unwrap_or(0);
        self.max_size
            .store(computed, std::sync::atomic::Ordering::Relaxed);
        computed
    }
}

/// Whether a pool element's template must be loaded through the registry's
/// template manager (`SinglePoolElement.getTemplate`,
/// `SinglePoolElement`).
pub fn template_of(
    manager: &crate::structure::StructureTemplateManager,
    element: &SinglePoolElement,
) -> Option<Arc<StructureTemplate>> {
    manager.get(&element.location)
}

/// `JigsawBlock.getFrontFacing` (`JigsawBlock`).
pub fn jigsaw_front(state: BlockState) -> Direction {
    front_and_top(state).0
}

/// `JigsawBlock.getTopFacing` (`JigsawBlock`).
pub fn jigsaw_top(state: BlockState) -> Direction {
    front_and_top(state).1
}

/// `FrontAndTop` (`FrontAndTop`) from the `orientation` block-state
/// property.
pub fn front_and_top(state: BlockState) -> (Direction, Direction) {
    static JIGSAW_LUT: std::sync::LazyLock<(u16, Box<[(Direction, Direction)]>)> =
        std::sync::LazyLock::new(|| {
            let Some(block) = mc_data::block::Block::from_name("minecraft:jigsaw") else {
                return (u16::MAX, Box::new([]));
            };
            let range = block.states();
            let start = *range.start();
            let entries: Vec<(Direction, Direction)> = range
                .map(|id| front_and_top_slow(BlockState(id)))
                .collect();
            (start, entries.into_boxed_slice())
        });
    let (start, lut) = &*JIGSAW_LUT;
    let idx = state.0.wrapping_sub(*start) as usize;
    if let Some(&pair) = lut.get(idx) {
        return pair;
    }
    front_and_top_slow(state)
}

fn front_and_top_slow(state: BlockState) -> (Direction, Direction) {
    match state.property("orientation").unwrap_or("north_up") {
        "down_east" => (Direction::Down, Direction::East),
        "down_north" => (Direction::Down, Direction::North),
        "down_south" => (Direction::Down, Direction::South),
        "down_west" => (Direction::Down, Direction::West),
        "up_east" => (Direction::Up, Direction::East),
        "up_north" => (Direction::Up, Direction::North),
        "up_south" => (Direction::Up, Direction::South),
        "up_west" => (Direction::Up, Direction::West),
        "west_up" => (Direction::West, Direction::Up),
        "east_up" => (Direction::East, Direction::Up),
        "south_up" => (Direction::South, Direction::Up),
        _ => (Direction::North, Direction::Up),
    }
}

/// `JigsawBlock.canAttach` (`JigsawBlock`): opposite fronts, equal
/// tops unless the source is ROLLABLE, and a null target name (feature
/// elements) or `source.target == target.name` (`JigsawBlock`).
pub fn jigsaw_can_attach(source: &JigsawBlockInfo, target: &JigsawBlockInfo) -> bool {
    let source_front = jigsaw_front(source.info.state);
    let target_front = jigsaw_front(target.info.state);
    let source_top = jigsaw_top(source.info.state);
    let target_top = jigsaw_top(target.info.state);
    let rollable = source.joint_type == JointType::Rollable;
    let name_ok = match target.name.as_deref() {
        None => true,
        Some(name) => &*source.target == name,
    };
    source_front == target_front.opposite() && (rollable || source_top == target_top) && name_ok
}

/// `StructurePoolElement.canBeReplaced` (`StructurePoolElement`):
/// terrain-matching projections may not place into non-air.
pub fn can_be_replaced(projection: Projection, level: &dyn StructureLevel, pos: BlockPos) -> bool {
    match projection {
        Projection::TerrainMatching => !level.block_state(pos).is_air(),
        Projection::Rigid => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every embedded `worldgen/template_pool/*.json` parses, every element's
    /// template id resolves to an embedded NBT template, and every `fallback`
    /// points at an embedded pool.
    #[test]
    fn every_template_pool_parses() {
        let registry = crate::structure::registry::global();
        let mut pools = 0usize;
        let mut elements = 0usize;
        let mut templates = 0usize;
        for id in crate::structure::assets::ids(crate::structure::assets::TEMPLATE_POOL) {
            let pool = registry
                .pool(id)
                .unwrap_or_else(|| panic!("pool {id} did not parse"));
            assert!(
                pool.fallback == "minecraft:empty" || registry.pool(&pool.fallback).is_some(),
                "pool {id} has a dangling fallback {}",
                pool.fallback
            );
            pools += 1;
            for (_, element) in &pool.elements {
                elements += 1;
                collect_template_ids(element, registry, &mut templates);
            }
        }
        assert!(pools > 100, "expected the full pool table, got {pools}");
        assert!(templates > 500, "expected the full template table, got {templates}");
        println!("template pools: {pools}, elements: {elements}, template refs: {templates}");
    }

    fn collect_template_ids(
        element: &StructurePoolElement,
        registry: &crate::structure::registry::StructureRegistry,
        count: &mut usize,
    ) {
        match element {
            StructurePoolElement::Single(e) | StructurePoolElement::LegacySingle(e) => {
                // The shipped `ancient_city/walls/no_corners` pool references
                // `minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5`,
                // which the jar does not contain; vanilla resolves it through
                // `StructureTemplateManager.getOrCreate`'s empty template
                // (`StructureTemplateManager`). Every other
                // reference must exist.
                const JAR_DANGLING: &str =
                    "minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5";
                if e.location != JAR_DANGLING {
                    assert!(
                        registry.templates.get(&e.location).is_some(),
                        "missing template {}",
                        e.location
                    );
                }
                // The processor list must resolve too (`ProcessorSettings.processors`).
                let _ = e.processors.processors(registry);
                *count += 1;
            }
            StructurePoolElement::List(e) => {
                for child in &e.elements {
                    collect_template_ids(child, registry, count);
                }
            }
            StructurePoolElement::Feature { .. } | StructurePoolElement::Empty => {}
        }
    }
}

#[cfg(test)]
mod element_tests {
    use super::*;

    /// `StructurePoolElement.CODEC` dispatch for all five element types
    /// (`StructurePoolElementType`).
    #[test]
    fn element_types_parse() {
        let single: Value = serde_json::from_str(
            r#"{"element_type":"minecraft:single_pool_element","location":"minecraft:village/plains/houses/plains_small_house_1","processors":"minecraft:mossify_10_percent","projection":"rigid"}"#,
        )
        .unwrap();
        let element = StructurePoolElement::from_json(&single).unwrap();
        assert!(matches!(element, StructurePoolElement::Single(_)));
        assert_eq!(element.get_projection(), Projection::Rigid);
        assert_eq!(element.get_ground_level_delta(), 1);

        let legacy: Value = serde_json::from_str(
            r#"{"element_type":"minecraft:legacy_single_pool_element","location":"minecraft:village/plains/town_centers/plains_meeting_point_2","processors":{"processors":[]},"projection":"rigid"}"#,
        )
        .unwrap();
        assert!(matches!(
            StructurePoolElement::from_json(&legacy).unwrap(),
            StructurePoolElement::LegacySingle(_)
        ));

        let list: Value = serde_json::from_str(
            r#"{"element_type":"minecraft:list_pool_element","elements":[{"element_type":"minecraft:empty_pool_element","projection":"rigid"}],"projection":"terrain_matching"}"#,
        )
        .unwrap();
        let element = StructurePoolElement::from_json(&list).unwrap();
        assert_eq!(element.get_projection(), Projection::TerrainMatching);

        let feature: Value = serde_json::from_str(
            r#"{"element_type":"minecraft:feature_pool_element","feature":"minecraft:oak","projection":"rigid"}"#,
        )
        .unwrap();
        assert!(matches!(
            StructurePoolElement::from_json(&feature).unwrap(),
            StructurePoolElement::Feature { .. }
        ));

        let empty: Value = serde_json::from_str(
            r#"{"element_type":"minecraft:empty_pool_element","projection":"terrain_matching"}"#,
        )
        .unwrap();
        let element = StructurePoolElement::from_json(&empty).unwrap();
        assert!(matches!(element, StructurePoolElement::Empty));
        // `EmptyPoolElement.<init>` (`EmptyPoolElement`).
        assert_eq!(element.get_projection(), Projection::TerrainMatching);

        // Unknown type / missing projection are errors.
        assert!(StructurePoolElement::from_json(&serde_json::json!({"element_type":"minecraft:nope","projection":"rigid"})).is_err());
        assert!(StructurePoolElement::from_json(&serde_json::json!({"element_type":"minecraft:single_pool_element","location":"minecraft:village/plains/houses/plains_small_house_1"})).is_err());
        // `EmptyPoolElement`'s unit codec takes no `projection`
        // (`EmptyPoolElement`; the shipped `ancient_city/sculk` pool
        // omits it).
        let bare_empty = StructurePoolElement::from_json(
            &serde_json::json!({"element_type":"minecraft:empty_pool_element"}),
        )
        .unwrap();
        assert!(matches!(bare_empty, StructurePoolElement::Empty));
        assert_eq!(bare_empty.get_projection(), Projection::TerrainMatching);
    }

    /// One committed pool file parses: `minecraft:village/plains/town_centers`
    /// (`worldgen/template_pool/village/plains/town_centers.json`), including
    /// the weight-expanded list (`StructureTemplatePool`) and the
    /// weighted draw.
    #[test]
    fn town_centers_pool_parses() {
        let json: Value = serde_json::from_str(
            crate::structure::assets::template_pool_json("minecraft:village/plains/town_centers")
                .expect("embedded pool"),
        )
        .unwrap();
        let pool = StructureTemplatePool::from_json("minecraft:village/plains/town_centers", &json)
            .expect("pool parses");
        assert_eq!(pool.elements.len(), 8);
        assert_eq!(pool.expanded.len(), 50 + 50 + 50 + 50 + 1 + 1 + 1 + 1);
        assert_eq!(pool.size(), 204);
        assert_eq!(pool.fallback, "minecraft:empty");
        // Every weight-expanded entry indexes a real element.
        for index in &pool.expanded {
            assert!((*index as usize) < pool.elements.len());
        }
        // A draw consumes exactly one bound and stays in range.
        let mut random = mc_random::WorldgenRandom::new(mc_random::RandomSource::create(20260930));
        for _ in 0..64 {
            assert!(pool.get_random_template(&mut random).is_some());
        }
        let shuffled = pool.get_shuffled_templates(&mut random);
        assert_eq!(shuffled.len(), pool.expanded.len());
    }

    #[test]
    fn pool_element_accepts_unnamespaced_types_and_inline_placed_feature() {
        // Un-namespaced empty_pool_element and single_pool_element parse cleanly.
        let empty = StructurePoolElement::from_json(&serde_json::json!({
            "element_type": "empty_pool_element"
        }))
        .expect("un-namespaced empty_pool_element");
        assert!(matches!(empty, StructurePoolElement::Empty));

        let single = StructurePoolElement::from_json(&serde_json::json!({
            "element_type": "single_pool_element",
            "location": "minecraft:village/plains/houses/plains_small_house_1",
            "processors": "minecraft:empty",
            "projection": "rigid"
        }))
        .expect("un-namespaced single_pool_element");
        assert!(matches!(single, StructurePoolElement::Single(_)));

        // Inline PlacedFeature JSON object inside feature_pool_element parses cleanly.
        let inline_feat = StructurePoolElement::from_json(&serde_json::json!({
            "element_type": "feature_pool_element",
            "projection": "rigid",
            "feature": {
                "feature": "minecraft:oak",
                "placement": []
            }
        }))
        .expect("inline PlacedFeature in feature_pool_element");
        assert!(
            matches!(inline_feat, StructurePoolElement::Feature { inline: Some(_), .. }),
            "inline PlacedFeature must populate `inline`"
        );
    }
}
