//! Vanilla 26.3 ids of the datapack registries that have no synchronized or static table
//! (`loot_table`, `predicate`, `recipe`, `dialog`, `worldgen/feature`, `worldgen/template_pool`),
//! loaded at runtime from `datapack_ids/*.txt`.

/// Every vanilla id of `registry` (`minecraft:loot_table`, …), or `None` when this module does not carry it.
pub fn vanilla(registry: &str) -> Option<Vec<&'static str>> {
    let ids = &crate::blob::store().datapack_ids;
    let slice = match registry {
        "minecraft:loot_table" => ids.loot_table,
        "minecraft:predicate" => ids.predicate,
        "minecraft:recipe" => ids.recipe,
        "minecraft:dialog" => ids.dialog,
        "minecraft:worldgen/feature" => ids.worldgen_feature,
        "minecraft:worldgen/template_pool" => ids.worldgen_template_pool,
        _ => return None,
    };
    Some(slice.to_vec())
}
