//! The `configured_feature` registry value: one variant per `Feature`
//! subclass (`Feature`), its JSON decoding
//! (`Feature.configuredCodec`, `Feature`) and dispatch to the
//! family port's `place_*` function.
//!
//! References (`Holder<ConfiguredFeature>` / `Holder<PlacedFeature>` in
//! vanilla, `RegistryFileCodec` accepts an inline object or a registry id) are
//! [`ConfiguredRef`] / [`PlacedRef`]: `Id` resolves through the registry at
//! use time, `Inline` owns the nested definition.

use serde_json::Value;

use crate::feature::placement::PlacedFeature;
use crate::feature::registry::FeatureRegistry;
use crate::feature::{FeaturePlaceContext, WorldgenContext};
use crate::feature::providers::{parse_weighted_list, WeightedList};
use crate::feature::{FeatureLevel, Rng};

/// `Holder<ConfiguredFeature<?, ?>>` (`PlacedFeature`,
/// `RandomFeatureConfiguration`).
#[derive(Clone, Debug)]
pub enum ConfiguredRef {
    Id(String),
    Inline(Box<ConfiguredFeature>),
}

impl ConfiguredRef {
    /// `RegistryFileCodec` decode (`RegistryFileCodec`).
    pub fn parse(v: &Value) -> ConfiguredRef {
        if let Some(id) = v.as_str() {
            ConfiguredRef::Id(id.to_string())
        } else {
            ConfiguredRef::Inline(Box::new(ConfiguredFeature::parse(v)))
        }
    }

    /// `Holder.value()`.
    pub fn get<'a>(&'a self, registry: &'a FeatureRegistry) -> &'a ConfiguredFeature {
        match self {
            ConfiguredRef::Id(id) => registry
                .configured_by_id(id)
                .unwrap_or_else(|| panic!("unknown configured feature {id}")),
            ConfiguredRef::Inline(feature) => feature,
        }
    }
}

/// `Holder<PlacedFeature>` (`PlacedFeature`).
#[derive(Clone, Debug)]
pub enum PlacedRef {
    Id(String),
    Inline(Box<PlacedFeature>),
}

impl PlacedRef {
    pub fn parse(v: &Value) -> PlacedRef {
        if let Some(id) = v.as_str() {
            PlacedRef::Id(id.to_string())
        } else {
            PlacedRef::Inline(Box::new(crate::feature::placement::parse_direct(v)))
        }
    }

    pub fn get<'a>(&'a self, registry: &'a FeatureRegistry) -> &'a PlacedFeature {
        match self {
            PlacedRef::Id(id) => registry
                .placed_by_id(id)
                .unwrap_or_else(|| panic!("unknown placed feature {id}")),
            PlacedRef::Inline(feature) => feature,
        }
    }
}

/// One `Feature` subclass with its configuration (`Feature.configuredCodec`).
#[derive(Clone, Debug)]
pub enum ConfiguredFeature {
    /// `minecraft:no_op` (`NoOpFeature`).
    NoOp,
    /// `minecraft:tree` (`TreeFeature`).
    Tree(crate::feature::tree::TreeConfiguration),
    /// `minecraft:fallen_tree` (`FallenTreeFeature`).
    FallenTree(crate::feature::nether::FallenTreeConfiguration),
    /// `minecraft:block_pile` (`BlockPileFeature`).
    BlockPile(crate::feature::vegetation::BlockPileConfiguration),
    /// `minecraft:spring_feature` (`SpringFeature`).
    Spring(crate::feature::spring::SpringConfiguration),
    /// `minecraft:chorus_plant` (`ChorusPlantFeature`).
    ChorusPlant,
    /// `minecraft:replace_single_block` (`ReplaceBlockFeature`).
    ReplaceSingleBlock(crate::feature::misc::ReplaceBlockConfiguration),
    /// `minecraft:void_start_platform` (`VoidStartPlatformFeature`).
    VoidStartPlatform,
    /// `minecraft:desert_well` (`DesertWellFeature`).
    DesertWell,
    /// `minecraft:fossil` (`FossilFeature`) — the template-pair fossil
    /// (`crate::feature::fossil`).
    Fossil(FossilConfiguration),
    /// `minecraft:huge_red_mushroom` (`HugeRedMushroomFeature`).
    HugeRedMushroom(crate::feature::mushrooms::HugeMushroomFeatureConfiguration),
    /// `minecraft:huge_brown_mushroom` (`HugeBrownMushroomFeature`).
    HugeBrownMushroom(crate::feature::mushrooms::HugeMushroomFeatureConfiguration),
    /// `minecraft:spike` (`SpikeFeature`).
    Spike(crate::feature::end::SpikeConfiguration),
    /// `minecraft:glowstone_blob` (`GlowstoneFeature`).
    GlowstoneBlob,
    /// `minecraft:freeze_top_layer` (`SnowAndFreezeFeature`).
    FreezeTopLayer,
    /// `minecraft:vines` (`VinesFeature`).
    Vines,
    /// `minecraft:block_column` (`BlockColumnFeature`).
    BlockColumn(crate::feature::vegetation::BlockColumnConfiguration),
    /// `minecraft:vegetation_patch` (`VegetationPatchFeature`).
    VegetationPatch(crate::feature::patch::VegetationPatchConfiguration),
    /// `minecraft:waterlogged_vegetation_patch`
    /// (`WaterloggedVegetationPatchFeature`).
    WaterloggedVegetationPatch(crate::feature::patch::VegetationPatchConfiguration),
    /// `minecraft:root_system` (`RootSystemFeature`).
    RootSystem(crate::feature::tree::roots::RootSystemConfiguration),
    /// `minecraft:multiface_growth` (`MultifaceGrowthFeature`).
    MultifaceGrowth(crate::feature::patch::MultifaceGrowthConfiguration),
    /// `minecraft:underwater_magma` (`UnderwaterMagmaFeature`).
    UnderwaterMagma(crate::feature::patch::UnderwaterMagmaConfiguration),
    /// `minecraft:monster_room` (`MonsterRoomFeature`).
    MonsterRoom,
    /// `minecraft:blue_ice` (`BlueIceFeature`).
    BlueIce,
    /// `minecraft:iceberg` (`IcebergFeature`).
    Iceberg(crate::feature::misc::BlockStateConfiguration),
    /// `minecraft:block_blob` (`BlockBlobFeature`).
    BlockBlob(crate::feature::mushrooms::BlockBlobConfiguration),
    /// `minecraft:disk` (`DiskFeature`).
    Disk(crate::feature::disk::DiskConfiguration),
    /// `minecraft:lake` (`LakeFeature`).
    Lake(crate::feature::lake::LakeConfiguration),
    /// `minecraft:ore` (`OreFeature`).
    Ore(crate::feature::ore::OreConfiguration),
    /// `minecraft:end_platform` (`EndPlatformFeature`).
    EndPlatform,
    /// `minecraft:end_spike` (`EndSpikeFeature`).
    EndSpike(crate::feature::end::EndSpikeConfiguration),
    /// `minecraft:end_island` (`EndIslandFeature`).
    EndIsland,
    /// `minecraft:end_gateway` (`EndGatewayFeature`).
    EndGateway(crate::feature::end::EndGatewayConfiguration),
    /// `minecraft:end_podium` (`EndPodiumFeature`) — not a registered
    /// `Feature` in 26.2 or 26.1.2 (no JSON can reference it); the exit portal
    /// podium is built directly as `new EndPodiumFeature(activated)`
    /// (`EnderDragonFight`).
    EndPodium,
    /// `minecraft:seagrass` (`SeagrassFeature`).
    Seagrass(crate::feature::water::ProbabilityFeatureConfiguration),
    /// `minecraft:kelp` (`KelpFeature`).
    Kelp,
    /// `minecraft:coral_tree` (`CoralTreeFeature`): `feature` is the placed feature each trunk and branch
    /// position is placed through (`this.feature.value().place(...)`).
    CoralTree(PlacedRef),
    /// `minecraft:coral_mushroom` (`CoralMushroomFeature`).
    CoralMushroom,
    /// `minecraft:coral_claw` (`CoralClawFeature`): `feature` as for `coral_tree`.
    CoralClaw(PlacedRef),
    /// `minecraft:sea_pickle` (`SeaPickleFeature`).
    SeaPickle(crate::feature::water::CountConfiguration),
    /// `minecraft:simple_block` (`SimpleBlockFeature`).
    SimpleBlock(crate::feature::vegetation::SimpleBlockConfiguration),
    /// `OverlayFeature` (`OverlayFeature`), new in 26.3: places every
    /// listed `Holder<PlacedFeature>` at the same origin, in order, without the
    /// biome check (`OverlayFeature`). A document may name a placed
    /// feature or inline it with its placement (`RegistryFileCodec`).
    Overlay(Vec<PlacedRef>),
    /// `RandomNeighborSpreadFeature` (`RandomNeighborSpreadFeature`),
    /// new in 26.3.
    RandomNeighborSpread(crate::feature::vegetation::RandomNeighborSpreadConfiguration),
    /// `SingleBlockPillarFeature` (`SingleBlockPillarFeature`), new in 26.3.
    SingleBlockPillar(crate::feature::vegetation::SingleBlockPillarConfiguration),
    /// `ProjectedRandomPatchySquare` (`ProjectedRandomPatchySquare`), new in 26.3.
    ProjectedRandomPatchySquare(
        crate::feature::vegetation::ProjectedRandomPatchySquareConfiguration,
    ),
    /// `SteppedColumnClusterFeature`
    /// (`SteppedColumnClusterFeature`), new in 26.3.
    SteppedColumnCluster(crate::feature::vegetation::SteppedColumnClusterConfiguration),
    /// `minecraft:bamboo` (`BambooFeature`).
    Bamboo(crate::feature::vegetation::ProbabilityFeatureConfiguration),
    /// `minecraft:huge_fungus` (`HugeFungusFeature`).
    HugeFungus(crate::feature::mushrooms::HugeFungusConfiguration),
    /// `minecraft:nether_forest_vegetation` (`NetherForestVegetationFeature`).
    NetherForestVegetation(crate::feature::vegetation::NetherForestVegetationConfig),
    /// `minecraft:weeping_vines` (`WeepingVinesFeature`).
    WeepingVines,
    /// `minecraft:twisting_vines` (`TwistingVinesFeature`).
    TwistingVines(crate::feature::vegetation::TwistingVinesConfig),
    /// `minecraft:basalt_columns` (`BasaltColumnsFeature`).
    BasaltColumns(crate::feature::nether::ColumnFeatureConfiguration),
    /// `minecraft:delta_feature` (`DeltaFeature`).
    DeltaFeature(crate::feature::nether::DeltaFeatureConfiguration),
    /// `minecraft:netherrack_replace_blobs` (`ReplaceBlobsFeature`).
    NetherrackReplaceBlobs(crate::feature::nether::ReplaceSphereConfiguration),
    /// `minecraft:fill_layer` (`FillLayerFeature`).
    FillLayer(crate::feature::misc::LayerConfiguration),
    /// `minecraft:bonus_chest` (`BonusChestFeature`).
    BonusChest,
    /// `minecraft:basalt_pillar` (`BasaltPillarFeature`).
    BasaltPillar,
    /// `minecraft:scattered_ore` (`ScatteredOreFeature`).
    ScatteredOre(crate::feature::ore::OreConfiguration),
    /// `minecraft:random_selector` (`RandomSelectorFeature`).
    RandomSelector(RandomFeatureConfiguration),
    /// `minecraft:simple_random_selector` (`SimpleRandomSelectorFeature`).
    SimpleRandomSelector(CompositeFeatureConfiguration),
    /// `minecraft:weighted_random_selector` (`WeightedRandomSelectorFeature`).
    WeightedRandomSelector(WeightedRandomFeatureConfiguration),
    /// `minecraft:sequence` (`SequenceFeature`).
    Sequence(CompositeFeatureConfiguration),
    /// `minecraft:random_boolean_selector` (`RandomBooleanSelectorFeature`).
    RandomBooleanSelector(RandomBooleanFeatureConfiguration),
    /// `minecraft:geode` (`GeodeFeature`).
    Geode(crate::feature::geode::GeodeConfiguration),
    /// `minecraft:speleothem_cluster` (`SpeleothemClusterFeature`).
    SpeleothemCluster(crate::feature::dripstone::SpeleothemClusterConfiguration),
    /// `minecraft:large_dripstone` / 26.4 `minecraft:large_speleothem`.
    LargeDripstone(crate::feature::dripstone::LargeDripstoneConfiguration),
    /// 26.4 `minecraft:crevasse`.
    Crevasse(crate::feature::crevasse::CrevasseConfiguration),
    /// `minecraft:speleothem` (`SpeleothemFeature`).
    Speleothem(crate::feature::dripstone::SpeleothemConfiguration),
    /// `minecraft:template` (`TemplateFeature`).
    Template(crate::feature::template::TemplateFeatureConfiguration),
    /// `minecraft:sculk_patch` (`SculkPatchFeature`).
    SculkPatch(crate::feature::patch::SculkPatchConfiguration),
}

/// `FossilFeatureConfiguration` (`FossilFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct FossilConfiguration {
    pub fossil_structures: Vec<String>,
    pub overlay_structures: Vec<String>,
    /// `fossilProcessors` / `overlayProcessors` (`HolderSet<StructureProcessorList>`,
    /// resolved by id against the structure registry at placement time; the
    /// shipped data uses one list each).
    pub fossil_processors: Vec<String>,
    pub overlay_processors: Vec<String>,
    pub max_empty_corners_allowed: i32,
}

impl FossilConfiguration {
    /// Parses a trusted (already validated) fossil feature; see [`Self::try_parse`].
    pub fn parse(v: &Value) -> Self {
        Self::try_parse(v).unwrap_or_else(|e| panic!("fossil feature: {e}"))
    }

    /// The 26.3 flattened `minecraft:fossil` codec (`FossilFeatureConfiguration`).
    /// A malformed document is an `Err`: the overlay checks every pack fossil at load
    /// (`Overlay::from_set`), so the placer never meets one.
    pub fn try_parse(v: &Value) -> Result<Self, String> {
        let strings = |key: &str| -> Result<Vec<String>, String> {
            v[key]
                .as_array()
                .ok_or_else(|| format!("{key} must be an array"))?
                .iter()
                .map(|s| {
                    s.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| format!("{key} entries must be strings"))
                })
                .collect()
        };
        // `HolderSetCodec`: a single id or a list of ids.
        let holder_set = |key: &str| -> Result<Vec<String>, String> {
            match &v[key] {
                Value::String(s) => Ok(vec![s.clone()]),
                Value::Array(_) => strings(key),
                other => Err(format!("{key}: holder set expected, got {other}")),
            }
        };
        Ok(Self {
            fossil_structures: strings("fossil_structures")?,
            overlay_structures: strings("overlay_structures")?,
            fossil_processors: holder_set("fossil_processors")?,
            overlay_processors: holder_set("overlay_processors")?,
            max_empty_corners_allowed: v["max_empty_corners_allowed"]
                .as_i64()
                .ok_or("max_empty_corners_allowed must be an integer")?
                as i32,
        })
    }
}

/// `RandomFeatureConfiguration` (`RandomFeatureConfiguration`) —
/// `default` is a `Holder<PlacedFeature>` in 26.1.
#[derive(Clone, Debug)]
pub struct RandomFeatureConfiguration {
    pub default_feature: PlacedRef,
    pub features: Vec<(PlacedRef, f32)>,
}

/// `CompositeFeatureConfiguration` (`CompositeFeatureConfiguration`):
/// the `features` `HolderSet<PlacedFeature>` of `simple_random_selector` and
/// `sequence`, decoded by `ExtraCodecs.nonEmptyHolderSet`.
#[derive(Clone, Debug)]
pub struct CompositeFeatureConfiguration {
    pub features: Vec<PlacedRef>,
}

impl CompositeFeatureConfiguration {
    /// `CompositeFeatureConfiguration.CODEC` (`CompositeFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        let features: Vec<PlacedRef> = v["features"]
            .as_array()
            .unwrap_or_else(|| panic!("composite features need an array: {v}"))
            .iter()
            .map(PlacedRef::parse)
            .collect();
        assert!(!features.is_empty(), "composite features must not be empty");
        Self { features }
    }
}

/// `WeightedRandomFeatureConfiguration` (`WeightedRandomFeatureConfiguration`):
/// `WeightedList.codec(PlacedFeature.CODEC)` of `Holder<PlacedFeature>` entries.
#[derive(Clone, Debug)]
pub struct WeightedRandomFeatureConfiguration {
    pub features: WeightedList<PlacedRef>,
}

/// `RandomBooleanFeatureConfiguration` (`RandomBooleanFeatureConfiguration`):
/// both fields are `Holder<PlacedFeature>`.
#[derive(Clone, Debug)]
pub struct RandomBooleanFeatureConfiguration {
    pub feature_true: PlacedRef,
    pub feature_false: PlacedRef,
}

impl ConfiguredFeature {
    /// `Feature.configuredCodec` dispatch on the JSON `type`
    /// (`Feature` + each `register(...)`).
    pub fn parse(v: &Value) -> ConfiguredFeature {
        // 26.3 flattened `configured_feature`: the config fields are siblings
        // of `type` in one object (`Feature.configuredCodec`'s element/type
        // split, `docs/26.3-upgrade-diff.md` §2/§5), unlike 26.2's
        // `{type, config:{...}}`. Both shapes are accepted.
        let config = if v.get("config").is_some() { &v["config"] } else { v };
        let types: &str = v["type"]
            .as_str()
            .unwrap_or_else(|| panic!("configured_feature without a type: {v}"));
        // `ResourceLocation` codec default: a bare type is `minecraft:<type>`.
        let normalized;
        let types: &str = if types.contains(':') {
            types
        } else {
            normalized = format!("minecraft:{types}");
            normalized.as_str()
        };
        match types {
            "minecraft:no_op" => ConfiguredFeature::NoOp,
            "minecraft:tree" => {
                ConfiguredFeature::Tree(crate::feature::tree::TreeConfiguration::parse(config))
            }
            "minecraft:fallen_tree" => ConfiguredFeature::FallenTree(
                crate::feature::nether::FallenTreeConfiguration::parse(config),
            ),
            // `OverlayFeature.CODEC` (`OverlayFeature`): a non-empty
            // `HolderSet` of `PlacedFeature`s. A list codec accepts a bare element
            // as a one-entry list.
            "minecraft:overlay" => ConfiguredFeature::Overlay(match &v["features"] {
                Value::Array(list) => list.iter().map(PlacedRef::parse).collect(),
                single @ (Value::Object(_) | Value::String(_)) => vec![PlacedRef::parse(single)],
                other => panic!("overlay without features: {other}"),
            }),
            "minecraft:random_neighbor_spread" => ConfiguredFeature::RandomNeighborSpread(
                crate::feature::vegetation::RandomNeighborSpreadConfiguration::parse(v),
            ),
            "minecraft:single_block_pillar" => ConfiguredFeature::SingleBlockPillar(
                crate::feature::vegetation::SingleBlockPillarConfiguration::parse(v),
            ),
            "minecraft:projected_random_patchy_square" => {
                ConfiguredFeature::ProjectedRandomPatchySquare(
                    crate::feature::vegetation::ProjectedRandomPatchySquareConfiguration::parse(v),
                )
            }
            "minecraft:stepped_column_cluster" => ConfiguredFeature::SteppedColumnCluster(
                crate::feature::vegetation::SteppedColumnClusterConfiguration::parse(v),
            ),
            "minecraft:block_pile" => ConfiguredFeature::BlockPile(
                crate::feature::vegetation::BlockPileConfiguration::parse(config),
            ),
            "minecraft:spring_feature" => ConfiguredFeature::Spring(
                crate::feature::spring::SpringConfiguration::parse(config),
            ),
            "minecraft:chorus_plant" => ConfiguredFeature::ChorusPlant,
            "minecraft:replace_single_block" => ConfiguredFeature::ReplaceSingleBlock(
                crate::feature::misc::ReplaceBlockConfiguration::parse(config),
            ),
            "minecraft:void_start_platform" => ConfiguredFeature::VoidStartPlatform,
            "minecraft:desert_well" => ConfiguredFeature::DesertWell,
            "minecraft:fossil" => {
                ConfiguredFeature::Fossil(FossilConfiguration::parse(config))
            }
            "minecraft:huge_red_mushroom" => ConfiguredFeature::HugeRedMushroom(
                crate::feature::mushrooms::HugeMushroomFeatureConfiguration::parse(config),
            ),
            "minecraft:huge_brown_mushroom" => ConfiguredFeature::HugeBrownMushroom(
                crate::feature::mushrooms::HugeMushroomFeatureConfiguration::parse(config),
            ),
            "minecraft:spike" => {
                ConfiguredFeature::Spike(crate::feature::end::SpikeConfiguration::parse(config))
            }
            "minecraft:glowstone_blob" => ConfiguredFeature::GlowstoneBlob,
            "minecraft:freeze_top_layer" => ConfiguredFeature::FreezeTopLayer,
            "minecraft:vines" => ConfiguredFeature::Vines,
            "minecraft:block_column" => ConfiguredFeature::BlockColumn(
                crate::feature::vegetation::BlockColumnConfiguration::parse(config),
            ),
            "minecraft:vegetation_patch" => ConfiguredFeature::VegetationPatch(
                crate::feature::patch::VegetationPatchConfiguration::parse(config),
            ),
            "minecraft:waterlogged_vegetation_patch" => {
                ConfiguredFeature::WaterloggedVegetationPatch(
                    crate::feature::patch::VegetationPatchConfiguration::parse(config),
                )
            }
            "minecraft:root_system" => ConfiguredFeature::RootSystem(
                crate::feature::tree::roots::RootSystemConfiguration::parse(config),
            ),
            "minecraft:multiface_growth" => ConfiguredFeature::MultifaceGrowth(
                crate::feature::patch::MultifaceGrowthConfiguration::parse(config),
            ),
            "minecraft:underwater_magma" => ConfiguredFeature::UnderwaterMagma(
                crate::feature::patch::UnderwaterMagmaConfiguration::parse(config),
            ),
            "minecraft:monster_room" => ConfiguredFeature::MonsterRoom,
            "minecraft:blue_ice" => ConfiguredFeature::BlueIce,
            "minecraft:iceberg" => ConfiguredFeature::Iceberg(
                crate::feature::misc::BlockStateConfiguration::parse(config),
            ),
            "minecraft:block_blob" => ConfiguredFeature::BlockBlob(
                crate::feature::mushrooms::BlockBlobConfiguration::parse(config),
            ),
            "minecraft:disk" => {
                ConfiguredFeature::Disk(crate::feature::disk::DiskConfiguration::parse(config))
            }
            "minecraft:lake" => {
                ConfiguredFeature::Lake(crate::feature::lake::LakeConfiguration::parse(config))
            }
            "minecraft:ore" => {
                ConfiguredFeature::Ore(crate::feature::ore::OreConfiguration::parse(config))
            }
            "minecraft:end_platform" => ConfiguredFeature::EndPlatform,
            "minecraft:end_spike" => ConfiguredFeature::EndSpike(
                crate::feature::end::EndSpikeConfiguration::parse(config),
            ),
            "minecraft:end_island" => ConfiguredFeature::EndIsland,
            "minecraft:end_gateway" => ConfiguredFeature::EndGateway(
                crate::feature::end::EndGatewayConfiguration::parse(config),
            ),
            "minecraft:end_podium" => ConfiguredFeature::EndPodium,
            "minecraft:seagrass" => ConfiguredFeature::Seagrass(
                crate::feature::water::ProbabilityFeatureConfiguration::parse(config),
            ),
            "minecraft:kelp" => ConfiguredFeature::Kelp,
            "minecraft:coral_tree" => ConfiguredFeature::CoralTree(PlacedRef::parse(&config["feature"])),
            "minecraft:coral_mushroom" => ConfiguredFeature::CoralMushroom,
            "minecraft:coral_claw" => ConfiguredFeature::CoralClaw(PlacedRef::parse(&config["feature"])),
            "minecraft:sea_pickle" => ConfiguredFeature::SeaPickle(
                crate::feature::water::CountConfiguration::parse(config),
            ),
            "minecraft:simple_block" => ConfiguredFeature::SimpleBlock(
                crate::feature::vegetation::SimpleBlockConfiguration::parse(config),
            ),
            "minecraft:bamboo" => ConfiguredFeature::Bamboo(
                crate::feature::vegetation::ProbabilityFeatureConfiguration::parse(config),
            ),
            "minecraft:huge_fungus" => ConfiguredFeature::HugeFungus(
                crate::feature::mushrooms::HugeFungusConfiguration::parse(config),
            ),
            "minecraft:nether_forest_vegetation" => {
                ConfiguredFeature::NetherForestVegetation(
                    crate::feature::vegetation::NetherForestVegetationConfig::parse(config),
                )
            }
            "minecraft:weeping_vines" => ConfiguredFeature::WeepingVines,
            "minecraft:twisting_vines" => ConfiguredFeature::TwistingVines(
                crate::feature::vegetation::TwistingVinesConfig::parse(config),
            ),
            "minecraft:basalt_columns" => ConfiguredFeature::BasaltColumns(
                crate::feature::nether::ColumnFeatureConfiguration::parse(config),
            ),
            "minecraft:delta_feature" => ConfiguredFeature::DeltaFeature(
                crate::feature::nether::DeltaFeatureConfiguration::parse(config),
            ),
            "minecraft:netherrack_replace_blobs" => {
                ConfiguredFeature::NetherrackReplaceBlobs(
                    crate::feature::nether::ReplaceSphereConfiguration::parse(config),
                )
            }
            "minecraft:fill_layer" => ConfiguredFeature::FillLayer(
                crate::feature::misc::LayerConfiguration::parse(config),
            ),
            "minecraft:bonus_chest" => ConfiguredFeature::BonusChest,
            "minecraft:basalt_pillar" => ConfiguredFeature::BasaltPillar,
            "minecraft:scattered_ore" => ConfiguredFeature::ScatteredOre(
                crate::feature::ore::OreConfiguration::parse(config),
            ),
            "minecraft:random_selector" => {
                ConfiguredFeature::RandomSelector(RandomFeatureConfiguration {
                    default_feature: PlacedRef::parse(&config["default"]),
                    features: config["features"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|entry| {
                            (
                                PlacedRef::parse(&entry["feature"]),
                                entry["chance"].as_f64().unwrap() as f32,
                            )
                        })
                        .collect(),
                })
            }
            "minecraft:simple_random_selector" => ConfiguredFeature::SimpleRandomSelector(
                CompositeFeatureConfiguration::parse(config),
            ),
            "minecraft:weighted_random_selector" => {
                ConfiguredFeature::WeightedRandomSelector(WeightedRandomFeatureConfiguration {
                    features: parse_weighted_list(&config["features"], PlacedRef::parse),
                })
            }
            "minecraft:sequence" => {
                ConfiguredFeature::Sequence(CompositeFeatureConfiguration::parse(config))
            }
            "minecraft:random_boolean_selector" => {
                ConfiguredFeature::RandomBooleanSelector(RandomBooleanFeatureConfiguration {
                    feature_true: PlacedRef::parse(&config["feature_true"]),
                    feature_false: PlacedRef::parse(&config["feature_false"]),
                })
            }
            "minecraft:geode" => ConfiguredFeature::Geode(
                crate::feature::geode::GeodeConfiguration::parse(config),
            ),
            "minecraft:speleothem_cluster" => ConfiguredFeature::SpeleothemCluster(
                crate::feature::dripstone::SpeleothemClusterConfiguration::parse(config),
            ),
            "minecraft:large_dripstone" | "minecraft:large_speleothem" => ConfiguredFeature::LargeDripstone(
                crate::feature::dripstone::LargeDripstoneConfiguration::parse(config),
            ),
            "minecraft:crevasse" => ConfiguredFeature::Crevasse(
                crate::feature::crevasse::CrevasseConfiguration::parse(config),
            ),
            "minecraft:speleothem" => ConfiguredFeature::Speleothem(
                crate::feature::dripstone::SpeleothemConfiguration::parse(config),
            ),
            "minecraft:template" => ConfiguredFeature::Template(
                crate::feature::template::TemplateFeatureConfiguration::parse(config),
            ),
            "minecraft:sculk_patch" => ConfiguredFeature::SculkPatch(
                crate::feature::patch::SculkPatchConfiguration::parse(config),
            ),
            other => panic!("unimplemented configured_feature type {other}"),
        }
    }

    /// `Feature.place(config, level, chunkGenerator, random, origin)`
    /// (`Feature`): the `ensureCanWrite` guard plus a context
    /// with no top feature.
    pub fn place_configured(
        &self,
        level: &mut dyn FeatureLevel,
        worldgen: &WorldgenContext,
        registry: &FeatureRegistry,
        random: &mut dyn Rng,
        origin: mc_data::math::BlockPos,
    ) -> bool {
        if !level.ensure_can_write(origin) {
            return false;
        }
        let mut ctx = FeaturePlaceContext {
            top_feature: None,
            level,
            worldgen,
            registry,
            random,
            origin,
        };
        self.place(&mut ctx)
    }

    /// `Feature.place(FeaturePlaceContext)` dispatch.
    pub fn place(&self, ctx: &mut FeaturePlaceContext) -> bool {
        match self {
            ConfiguredFeature::NoOp => crate::feature::misc::place_no_op(ctx),
            ConfiguredFeature::Tree(config) => crate::feature::tree::place_tree(ctx, config),
            ConfiguredFeature::FallenTree(config) => {
                crate::feature::nether::place_fallen_tree(ctx, config)
            }
            ConfiguredFeature::BlockPile(config) => {
                crate::feature::vegetation::place_block_pile(ctx, config)
            }
            // `OverlayFeature.place` (`OverlayFeature`): every listed
            // placed feature runs at the same origin through `FeaturePlacer.place`
            // (no biome check, `OverlayFeature`); the result is the OR.
            ConfiguredFeature::Overlay(features) => {
                let mut placed_any = false;
                for feature in features {
                    placed_any |= feature.get(ctx.registry).place(
                        ctx.level,
                        ctx.worldgen,
                        ctx.registry,
                        ctx.random,
                        ctx.origin,
                    );
                }
                placed_any
            }
            ConfiguredFeature::RandomNeighborSpread(config) => {
                crate::feature::vegetation::place_random_neighbor_spread(ctx, config)
            }
            ConfiguredFeature::SingleBlockPillar(config) => {
                crate::feature::vegetation::place_single_block_pillar(ctx, config)
            }
            ConfiguredFeature::ProjectedRandomPatchySquare(config) => {
                crate::feature::vegetation::place_projected_random_patchy_square(ctx, config)
            }
            ConfiguredFeature::SteppedColumnCluster(config) => {
                crate::feature::vegetation::place_stepped_column_cluster(ctx, config)
            }
            ConfiguredFeature::Spring(config) => crate::feature::spring::place_spring(ctx, config),
            ConfiguredFeature::ChorusPlant => crate::feature::end::place_chorus_plant(ctx),
            ConfiguredFeature::ReplaceSingleBlock(config) => {
                crate::feature::misc::place_replace_single_block(ctx, config)
            }
            ConfiguredFeature::VoidStartPlatform => {
                crate::feature::misc::place_void_start_platform(ctx)
            }
            ConfiguredFeature::DesertWell => crate::feature::misc::place_desert_well(ctx),
            ConfiguredFeature::Fossil(config) => crate::feature::fossil::place_fossil(ctx, config),
            ConfiguredFeature::HugeRedMushroom(config) => {
                crate::feature::mushrooms::place_huge_red_mushroom(ctx, config)
            }
            ConfiguredFeature::HugeBrownMushroom(config) => {
                crate::feature::mushrooms::place_huge_brown_mushroom(ctx, config)
            }
            ConfiguredFeature::Spike(config) => crate::feature::end::place_spike(ctx, config),
            ConfiguredFeature::GlowstoneBlob => {
                crate::feature::mushrooms::place_glowstone_blob(ctx)
            }
            ConfiguredFeature::FreezeTopLayer => crate::feature::misc::place_freeze_top_layer(ctx),
            ConfiguredFeature::Vines => crate::feature::vegetation::place_vines(ctx),
            ConfiguredFeature::BlockColumn(config) => {
                crate::feature::vegetation::place_block_column(ctx, config)
            }
            ConfiguredFeature::VegetationPatch(config) => {
                crate::feature::patch::place_vegetation_patch(ctx, config)
            }
            ConfiguredFeature::WaterloggedVegetationPatch(config) => {
                crate::feature::patch::place_waterlogged_vegetation_patch(ctx, config)
            }
            ConfiguredFeature::RootSystem(config) => {
                crate::feature::tree::roots::place_root_system(ctx, config)
            }
            ConfiguredFeature::MultifaceGrowth(config) => {
                crate::feature::patch::place_multiface_growth(ctx, config)
            }
            ConfiguredFeature::UnderwaterMagma(config) => {
                crate::feature::patch::place_underwater_magma(ctx, config)
            }
            ConfiguredFeature::MonsterRoom => crate::feature::misc::place_monster_room(ctx),
            ConfiguredFeature::BlueIce => crate::feature::mushrooms::place_blue_ice(ctx),
            ConfiguredFeature::Iceberg(config) => {
                crate::feature::misc::place_iceberg(ctx, config)
            }
            ConfiguredFeature::BlockBlob(config) => {
                crate::feature::mushrooms::place_block_blob(ctx, config)
            }
            ConfiguredFeature::Disk(config) => crate::feature::disk::place_disk(ctx, config),
            ConfiguredFeature::Lake(config) => crate::feature::lake::place_lake(ctx, config),
            ConfiguredFeature::Ore(config) => crate::feature::ore::place_ore(ctx, config),
            ConfiguredFeature::EndPlatform => crate::feature::end::place_end_platform(ctx),
            ConfiguredFeature::EndSpike(config) => {
                crate::feature::end::place_end_spike(ctx, config)
            }
            ConfiguredFeature::EndIsland => crate::feature::end::place_end_island(ctx),
            ConfiguredFeature::EndGateway(config) => {
                crate::feature::end::place_end_gateway(ctx, config)
            }
            ConfiguredFeature::EndPodium => crate::feature::end::place_end_podium(ctx),
            ConfiguredFeature::Seagrass(config) => {
                crate::feature::water::place_seagrass(ctx, config)
            }
            ConfiguredFeature::Kelp => crate::feature::water::place_kelp(ctx),
            ConfiguredFeature::CoralTree(feature) => crate::feature::water::place_coral_tree(ctx, feature),
            ConfiguredFeature::CoralMushroom => crate::feature::water::place_coral_mushroom(ctx),
            ConfiguredFeature::CoralClaw(feature) => crate::feature::water::place_coral_claw(ctx, feature),
            ConfiguredFeature::SeaPickle(config) => {
                crate::feature::water::place_sea_pickle(ctx, config)
            }
            ConfiguredFeature::SimpleBlock(config) => {
                crate::feature::vegetation::place_simple_block(ctx, config)
            }
            ConfiguredFeature::Bamboo(config) => crate::feature::vegetation::place_bamboo(ctx, config),
            ConfiguredFeature::HugeFungus(config) => {
                crate::feature::mushrooms::place_huge_fungus(ctx, config)
            }
            ConfiguredFeature::NetherForestVegetation(config) => {
                crate::feature::vegetation::place_nether_forest_vegetation(ctx, config)
            }
            ConfiguredFeature::WeepingVines => {
                crate::feature::vegetation::place_weeping_vines(ctx)
            }
            ConfiguredFeature::TwistingVines(config) => {
                crate::feature::vegetation::place_twisting_vines(ctx, config)
            }
            ConfiguredFeature::BasaltColumns(config) => {
                crate::feature::nether::place_basalt_columns(ctx, config)
            }
            ConfiguredFeature::DeltaFeature(config) => {
                crate::feature::nether::place_delta_feature(ctx, config)
            }
            ConfiguredFeature::NetherrackReplaceBlobs(config) => {
                crate::feature::nether::place_netherrack_replace_blobs(ctx, config)
            }
            ConfiguredFeature::FillLayer(config) => {
                crate::feature::misc::place_fill_layer(ctx, config)
            }
            ConfiguredFeature::BonusChest => crate::feature::misc::place_bonus_chest(ctx),
            ConfiguredFeature::BasaltPillar => crate::feature::nether::place_basalt_pillar(ctx),
            ConfiguredFeature::ScatteredOre(config) => {
                crate::feature::ore::place_scattered_ore(ctx, config)
            }
            // `RandomSelectorFeature.place` (`RandomSelectorFeature`).
            ConfiguredFeature::RandomSelector(config) => {
                for (feature, chance) in &config.features {
                    if ctx.random.next_float() < *chance {
                        return feature
                            .get(ctx.registry)
                            .place(ctx.level, ctx.worldgen, ctx.registry, ctx.random, ctx.origin);
                    }
                }
                config.default_feature.get(ctx.registry).place(
                    ctx.level,
                    ctx.worldgen,
                    ctx.registry,
                    ctx.random,
                    ctx.origin,
                )
            }
            // `SimpleRandomSelectorFeature.place` (`SimpleRandomSelectorFeature`).
            ConfiguredFeature::SimpleRandomSelector(config) => {
                let index = ctx.random.next_int_bound(config.features.len() as i32) as usize;
                config.features[index].get(ctx.registry).place(
                    ctx.level,
                    ctx.worldgen,
                    ctx.registry,
                    ctx.random,
                    ctx.origin,
                )
            }
            // `WeightedRandomSelectorFeature.place` (`WeightedRandomSelectorFeature`):
            // `config.features().getRandom(random)` is empty (no RNG draw) for a zero total weight.
            ConfiguredFeature::WeightedRandomSelector(config) => {
                if config.features.total_weight == 0 {
                    return false;
                }
                config.features.get_random(ctx.random).get(ctx.registry).place(
                    ctx.level,
                    ctx.worldgen,
                    ctx.registry,
                    ctx.random,
                    ctx.origin,
                )
            }
            // `SequenceFeature.place` (`SequenceFeature`): stops at the first
            // failing feature.
            ConfiguredFeature::Sequence(config) => {
                for feature in &config.features {
                    if !feature.get(ctx.registry).place(
                        ctx.level,
                        ctx.worldgen,
                        ctx.registry,
                        ctx.random,
                        ctx.origin,
                    ) {
                        return false;
                    }
                }
                true
            }
            // `RandomBooleanSelectorFeature.place` (`RandomBooleanSelectorFeature`).
            ConfiguredFeature::RandomBooleanSelector(config) => {
                let result = ctx.random.next_boolean();
                let ref_ = if result {
                    &config.feature_true
                } else {
                    &config.feature_false
                };
                ref_.get(ctx.registry).place(
                    ctx.level,
                    ctx.worldgen,
                    ctx.registry,
                    ctx.random,
                    ctx.origin,
                )
            }
            ConfiguredFeature::Geode(config) => crate::feature::geode::place_geode(ctx, config),
            ConfiguredFeature::SpeleothemCluster(config) => {
                crate::feature::dripstone::place_speleothem_cluster(ctx, config)
            }
            ConfiguredFeature::LargeDripstone(config) => {
                crate::feature::dripstone::place_large_dripstone(ctx, config)
            }
            ConfiguredFeature::Crevasse(config) => {
                crate::feature::crevasse::place_crevasse(ctx, config)
            }
            ConfiguredFeature::Speleothem(config) => {
                crate::feature::dripstone::place_speleothem(ctx, config)
            }
            ConfiguredFeature::Template(config) => {
                crate::feature::template::place_template(ctx, config)
            }
            ConfiguredFeature::SculkPatch(config) => {
                crate::feature::patch::place_sculk_patch(ctx, config)
            }
        }
    }

    /// `PlacedFeature.getFeatures` sub-feature walk
    /// (`PlacedFeature`) over `ConfiguredFeature.getSubFeatures`
    /// (`ConfiguredFeature`).
    pub fn get_sub_features<'a>(
        &'a self,
        registry: &'a FeatureRegistry,
    ) -> Vec<&'a ConfiguredFeature> {
        let mut out: Vec<&'a ConfiguredFeature> = Vec::new();
        match self {
            // `RandomSelectorFeature.getSubFeatures` (`RandomSelectorFeature`):
            // each weighted feature's `getFeatures()`, then the default's.
            ConfiguredFeature::RandomSelector(config) => {
                for (feature, _) in &config.features {
                    out.extend(feature.get(registry).get_features(registry));
                }
                out.extend(config.default_feature.get(registry).get_features(registry));
            }
            // `SimpleRandomSelectorFeature.getSubFeatures` (`SimpleRandomSelectorFeature`).
            ConfiguredFeature::SimpleRandomSelector(config) => {
                for feature in &config.features {
                    out.extend(feature.get(registry).get_features(registry));
                }
            }
            // `WeightedRandomSelectorFeature.getSubFeatures` (`WeightedRandomSelectorFeature`).
            ConfiguredFeature::WeightedRandomSelector(config) => {
                for (feature, _) in &config.features.entries {
                    out.extend(feature.get(registry).get_features(registry));
                }
            }
            // `SequenceFeature.getSubFeatures` (`SequenceFeature`).
            ConfiguredFeature::Sequence(config) => {
                for feature in &config.features {
                    out.extend(feature.get(registry).get_features(registry));
                }
            }
            // `RandomBooleanSelectorFeature.getSubFeatures` (`RandomBooleanSelectorFeature`).
            ConfiguredFeature::RandomBooleanSelector(config) => {
                out.extend(config.feature_true.get(registry).get_features(registry));
                out.extend(config.feature_false.get(registry).get_features(registry));
            }
            // `OverlayFeature.getSubFeatures` (`OverlayFeature`).
            ConfiguredFeature::Overlay(features) => {
                for feature in features {
                    out.extend(feature.get(registry).get_features(registry));
                }
            }
            _ => {}
        }
        out
    }
}
