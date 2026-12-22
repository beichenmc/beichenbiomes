//! Runtime-loaded structure assets from `<data-dir>/worldgen/` (`structure`,
//! `structure_set`, `template_pool`, `processor_list`, `tags/worldgen/structure`)
//! and structure `.nbt` templates from `<data-dir>/worldgen/structure/`.

use crate::vanilla_assets::AssetTable;

pub static STRUCTURE: AssetTable = AssetTable::new(|a| a.structure);
pub static STRUCTURE_SET: AssetTable = AssetTable::new(|a| a.structure_set);
pub static TEMPLATE_POOL: AssetTable = AssetTable::new(|a| a.template_pool);
pub static PROCESSOR_LIST: AssetTable = AssetTable::new(|a| a.processor_list);
pub static STRUCTURE_TAGS: AssetTable = AssetTable::new(|a| a.structure_tags);

fn lookup(table: &[(&'static str, &'static str)], id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    table
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, body)| *body)
}

/// `worldgen/structure/<id>` JSON, `None` when the id is unknown.
pub fn structure_json(id: &str) -> Option<&'static str> {
    lookup(&STRUCTURE, id)
}

/// `worldgen/structure_set/<id>` JSON.
pub fn structure_set_json(id: &str) -> Option<&'static str> {
    lookup(&STRUCTURE_SET, id)
}

/// `worldgen/template_pool/<id>` JSON.
pub fn template_pool_json(id: &str) -> Option<&'static str> {
    lookup(&TEMPLATE_POOL, id)
}

/// `worldgen/processor_list/<id>` JSON.
pub fn processor_list_json(id: &str) -> Option<&'static str> {
    lookup(&PROCESSOR_LIST, id)
}

/// `worldgen/structure` tag `tag` as structure ids: a bare name or a `minecraft:`-prefixed
/// one (`on_jungle_explorer_maps`, `minecraft:eye_of_ender_located`). Nested `#tag` values
/// expand in document order and duplicates drop out, as `TagLoader` binds a tag
/// Unknown tags give an empty list.
pub fn structure_tag(tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    collect_structure_tag(tag.strip_prefix('#').unwrap_or(tag), &mut out, &mut seen, 0);
    out
}

fn collect_structure_tag(
    tag: &str,
    out: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    depth: u32,
) {
    // Tags nest a few levels at most in vanilla; the bound only guards against cycles.
    if depth > 8 {
        return;
    }
    // The tag table is keyed by qualified ids (`build.rs` `collect`: `minecraft:<stem>`), the
    // same as every other asset table: `lookup` qualifies a bare name and compares.
    let Some(body) = lookup(&STRUCTURE_TAGS, tag) else {
        return;
    };
    let doc: serde_json::Value = serde_json::from_str(body).expect("embedded structure tag is JSON");
    for value in doc["values"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
        if let Some(nested) = value.strip_prefix('#') {
            collect_structure_tag(nested, out, seen, depth + 1);
        } else {
            let id = if value.contains(':') { value.to_string() } else { format!("minecraft:{value}") };
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
    }
}

/// One structure template's raw NBT bytes (named root compound).
pub fn structure_nbt(id: &str) -> Option<&'static [u8]> {
    crate::vanilla_assets::structure_nbt(id)
}

/// All loaded ids of one JSON kind (sorted).
pub fn ids(table: impl AsRef<[(&'static str, &'static str)]>) -> Vec<&'static str> {
    table.as_ref().iter().map(|(id, _)| *id).collect()
}

/// Every loaded structure template id (sorted).
pub fn structure_nbt_ids() -> Vec<&'static str> {
    crate::vanilla_assets::structure_nbt_ids()
}

#[cfg(test)]
mod tests {
    use super::structure_tag;

    /// The map-explorer tags resolve (`StructureTags.ON_PLAINS_VILLAGE_MAPS`,
    /// `StructureTags.EYE_OF_ENDER_LOCATED`): bare, `minecraft:`-qualified and `#`-prefixed
    /// names all name the same tag, and a nested `#tag` expands.
    #[test]
    fn map_and_eye_tags_resolve() {
        assert_eq!(structure_tag("minecraft:on_plains_village_maps"), ["minecraft:village_plains"]);
        assert_eq!(structure_tag("on_plains_village_maps"), ["minecraft:village_plains"]);
        // 26.3 renamed the explorer-map tags per structure family
        // (`on_jungle_explorer_maps` -> `on_jungle_pyramid_maps`).
        assert_eq!(
            structure_tag("#minecraft:on_jungle_pyramid_maps"),
            ["minecraft:jungle_pyramid"]
        );
        // `on_swamp_explorer_maps` and `on_woodland_explorer_maps` were removed
        // with the same rename, so the 26.2 spellings now resolve to nothing.
        assert!(structure_tag("#minecraft:on_jungle_explorer_maps").is_empty());
        assert_eq!(structure_tag("#minecraft:eye_of_ender_located"), ["minecraft:stronghold"]);
        assert!(structure_tag("minecraft:no_such_tag").is_empty());
    }
}
