//! One module per vanilla structure type (`structures/**`, 12034 lines), the
//! `StructureType` dispatch, and the shared piece classes
//! (`ScatteredFeaturePiece`, `SinglePieceStructure`, `TemplateStructurePiece`,
//! `PoolElementStructurePiece`).
//!
//! `make_behavior` is the `BuiltInRegistries.STRUCTURE_TYPE.byNameCodec()`
//! dispatch used by the registry loader.

use serde_json::Value;

use crate::structure::StructureBehavior;

pub mod ancient_city;
pub mod bastion_remnant;
pub mod buried_treasure;
pub mod desert_pyramid;
pub mod end_city;
pub mod igloo;
pub mod jigsaw;
pub mod jungle_temple;
pub mod mineshaft;
pub mod nether_fortress;
pub mod nether_fossil;
pub mod ocean_monument;
pub mod ocean_ruin;
pub mod pillager_outpost;
pub mod pool_element_piece;
pub mod ruined_portal;
pub mod scattered_feature_piece;
pub mod single_piece_structure;
pub mod shipwreck;
pub mod stronghold;
pub mod swamp_hut;
pub mod template_piece;
pub mod trail_ruins;
pub mod trial_chambers;
pub mod woodland_mansion;

/// `BuiltInRegistries.STRUCTURE_TYPE` dispatch (`Structure`): the
/// JSON `type` field selects the structure class.
pub fn make_behavior(v: &Value) -> Result<Box<dyn StructureBehavior>, String> {
    let ty = v.get("type").and_then(Value::as_str).ok_or("structure without `type`")?;
    Ok(match ty {
        "minecraft:jigsaw" => Box::new(jigsaw::JigsawStructure::from_json(v)?),
        "minecraft:buried_treasure" => Box::new(buried_treasure::BuriedTreasureStructure::from_json(v)?),
        "minecraft:desert_pyramid" => Box::new(desert_pyramid::DesertPyramidStructure::from_json(v)?),
        "minecraft:end_city" => Box::new(end_city::EndCityStructure::from_json(v)?),
        "minecraft:fortress" => Box::new(nether_fortress::NetherFortressStructure::from_json(v)?),
        "minecraft:igloo" => Box::new(igloo::IglooStructure::from_json(v)?),
        "minecraft:jungle_temple" => Box::new(jungle_temple::JungleTempleStructure::from_json(v)?),
        "minecraft:mineshaft" => Box::new(mineshaft::MineshaftStructure::from_json(v)?),
        "minecraft:nether_fossil" => Box::new(nether_fossil::NetherFossilStructure::from_json(v)?),
        "minecraft:ocean_monument" => Box::new(ocean_monument::OceanMonumentStructure::from_json(v)?),
        "minecraft:ocean_ruin" => Box::new(ocean_ruin::OceanRuinStructure::from_json(v)?),
        "minecraft:ruined_portal" => Box::new(ruined_portal::RuinedPortalStructure::from_json(v)?),
        "minecraft:shipwreck" => Box::new(shipwreck::ShipwreckStructure::from_json(v)?),
        "minecraft:stronghold" => Box::new(stronghold::StrongholdStructure::from_json(v)?),
        "minecraft:swamp_hut" => Box::new(swamp_hut::SwampHutStructure::from_json(v)?),
        "minecraft:woodland_mansion" => Box::new(woodland_mansion::WoodlandMansionStructure::from_json(v)?),
        other => return Err(format!("unknown structure type {other}")),
    })
}
