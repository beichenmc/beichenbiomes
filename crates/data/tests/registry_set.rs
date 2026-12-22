//! Tests for the runtime registry overlay (W11 datapack packs).

use std::path::PathBuf;

use mc_data::registry_set::RegistrySet;
use mc_data::synced;

/// A tiny vanilla "base" callback for tests — one biome + one
/// dimension_type, so overlay mechanics can be observed without
/// the full embedded tables.
fn test_base(layer: &str) -> Vec<(String, String)> {
    match layer {
        "worldgen/biome" => vec![(
            "minecraft:plains".to_string(),
            r#"{"has_precipitation":true,"temperature":0.8,"downfall":0.4,"effects":{"water_color":4159204,"foliage_color":6975545}}"#
                .to_string(),
        )],
        "dimension_type" => vec![(
            "minecraft:overworld".to_string(),
            format!(
                r#"{{"has_fixed_time":false,"has_skylight":true,"has_ceiling":false,"has_ender_dragon_fight":false,"coordinate_scale":1.0,"min_y":-64,"height":384,"logical_height":384,"infiniburn":"{}","ambient_light":0.0}}"#,
                "#minecraft:infiniburn_overworld"
            ),
        )],
        _ => Vec::new(),
    }
}

/// Write a JSON file (creating parent dirs).
fn write_json(root: &std::path::Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("json parent")).expect("mkdir");
    std::fs::write(path, text).expect("write json");
}

#[test]
fn vanilla_matches_static_synced() {
    let set = RegistrySet::vanilla();
    // Every static synced registry is present, in order, with
    // identical entry lists and data.
    assert_eq!(set.synced().len(), synced::ALL.len());
    for (owned, static_reg) in set.synced().iter().zip(synced::ALL.iter()) {
        assert_eq!(owned.name, static_reg.name);
        assert_eq!(owned.entries.len(), static_reg.entries.len());
        assert_eq!(owned.data.len(), static_reg.data.len());
        for (a, b) in owned.entries.iter().zip(static_reg.entries.iter()) {
            assert_eq!(a, b);
        }
        for (a, b) in owned.data.iter().zip(static_reg.data.iter()) {
            assert_eq!(a, b);
        }
    }
    // Biome id lookup matches the static resolver.
    for name in ["minecraft:plains", "minecraft:badlands"] {
        assert_eq!(
            set.biome_id(name),
            synced::entry_id("minecraft:worldgen/biome", name),
            "biome_id({name})"
        );
    }
    // Biome names resolve both ways over the full static list.
    let biome_reg = synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:worldgen/biome")
        .expect("biome registry");
    for id in 0..biome_reg.entries.len() {
        let name = set.biome_name(id as u16).expect("name");
        assert_eq!(set.biome_id(name), Some(id as u16), "roundtrip {id}");
    }
}

#[test]
fn pack_load_sorted_union_and_tag_merge() {
    let tmp = std::env::temp_dir().join("rs-registry-set-test");
    let pack = tmp.join("testpack");
    let _ = std::fs::remove_dir_all(&pack);

    // Pack adds two biomes (one sorts before plains by path
    // — "aa_valley" < "plains"), replaces the vanilla plains
    // doc (same id, minecraft namespace), and adds a biome
    // tag referencing both a vanilla and a pack biome.
    write_json(
        &pack,
        "data/terralith/worldgen/biome/aa_valley.json",
        r#"{"has_precipitation":true,"temperature":0.5,"downfall":0.9,"effects":{"water_color":4159204}}"#,
    );
    write_json(
        &pack,
        "data/terralith/worldgen/biome/basalt_beach.json",
        r#"{"has_precipitation":false,"temperature":2.0,"downfall":0.0,"effects":{"water_color":4159204}}"#,
    );
    write_json(
        &pack,
        "data/minecraft/worldgen/biome/plains.json",
        r#"{"has_precipitation":true,"temperature":1.2,"downfall":0.1,"effects":{"water_color":9999999}}"#,
    );
    write_json(
        &pack,
        "data/terralith/tags/worldgen/biome/test_tag.json",
        r#"{"replace":false,"values":["minecraft:plains","terralith:aa_valley"]}"#,
    );

    let set = RegistrySet::load(&[pack.clone()], test_base).expect("load");
    assert_eq!(set.packs(), ["testpack"]);

    // Sorted union: identifiers ordered by path, then namespace.
    let ids = set.layer_ids("worldgen/biome");
    let expected: Vec<String> = vec![
        "terralith:aa_valley".to_string(),
        "terralith:basalt_beach".to_string(),
        "minecraft:plains".to_string(),
    ];
    assert_eq!(ids, expected, "sorted union by (path, namespace)");

    // Biome ids over the overlay follow the same order: the
    // sorted union interleaves pack ids among the full
    // vanilla list, so assert relative positions, not
    // absolute indices.
    let aa = set.biome_id("terralith:aa_valley").unwrap();
    let beach = set.biome_id("terralith:basalt_beach").unwrap();
    let plains = set.biome_id("minecraft:plains").unwrap();
    assert!(aa < beach, "aa_valley before basalt_beach");
    assert!(beach < plains, "basalt_beach before plains");
    assert_eq!(set.biome_name(aa), Some("terralith:aa_valley"));

    // Pack-replaced vanilla doc: the SNBT is re-encoded from the
    // pack JSON in 26.4 flat format (root temperature 1.2f, "#rrggbb"
    // color strings, no nested `climate`), and marked non-vanilla-core.
    let synced = set
        .synced_registry("minecraft:worldgen/biome")
        .expect("biome reg");
    let plains_idx = synced.entries.iter().position(|e| e == "minecraft:plains").unwrap();
    assert!(!synced.from_vanilla_core[plains_idx]);
    assert!(!synced.data[plains_idx].contains("climate:"));
    assert!(
        synced.data[plains_idx].contains("temperature:1.2f"),
        "re-encoded plains SNBT: {}",
        synced.data[plains_idx]
    );
    assert!(
        synced.data[plains_idx].contains("water_color:\"#98967f\""),
        "STRING_RGB_COLOR hex format: {}",
        synced.data[plains_idx]
    );

    // Untouched vanilla biome stays verbatim and marked `from_vanilla_core = true`.
    let badlands_idx = synced.entries.iter().position(|e| e == "minecraft:badlands").unwrap();
    assert!(synced.from_vanilla_core[badlands_idx]);
    assert!(!synced.data[badlands_idx].contains("climate:"));
    assert!(synced.data[badlands_idx].contains("attributes:"));

    // Pack-new biome carries encoded flat 26.4 data (client has no pack).
    let aa_idx = synced.entries.iter().position(|e| e == "terralith:aa_valley").unwrap();
    assert!(!synced.from_vanilla_core[aa_idx]);
    assert!(!synced.data[aa_idx].contains("climate:"));
    assert!(
        synced.data[aa_idx].contains("temperature:0.5f"),
        "new biome SNBT: {}",
        synced.data[aa_idx]
    );
    assert!(synced.data[aa_idx].contains("downfall:0.9f"));
    assert!(synced.data[aa_idx].contains("has_precipitation:1b"));
    assert!(synced.data[aa_idx].contains("water_color:\"#3f76e4\""));

    // The dimension_type registry is overlaid too — the
    // full vanilla list is present, with the base doc
    // re-encoded.
    let dt = set.synced_registry("minecraft:dimension_type").expect("dt reg");
    assert!(dt.entries.contains(&"minecraft:overworld".to_string()));
    let ow = dt.entries.iter().position(|e| e == "minecraft:overworld").unwrap();
    assert!(
        dt.data[ow].contains("coordinate_scale:1.0d"),
        "dimension_type SNBT: {}",
        dt.data[ow]
    );
    assert!(dt.data[ow].contains("height:384"));
    assert!(dt.data[ow].contains("min_y:-64"));

    // Tag merge: resolved to overlaid biome ids in file order
    // (plains first, then aa_valley).
    let tag = set.biome_tag("terralith:test_tag").expect("tag");
    let plains = set.biome_id("minecraft:plains").unwrap();
    let aa = set.biome_id("terralith:aa_valley").unwrap();
    assert_eq!(tag, &[plains, aa], "plains then aa_valley in file order");
    // Bare names resolve as minecraft:.
    assert_eq!(set.biome_tag("minecraft:test_tag"), None);
}

#[test]
fn tag_replace_semantics() {
    let tmp = std::env::temp_dir().join("rs-registry-set-test-replace");
    let pack = tmp.join("replpack");
    let _ = std::fs::remove_dir_all(&pack);
    write_json(
        &pack,
        "data/test/worldgen/biome/pack_biome.json",
        r#"{"has_precipitation":true,"temperature":0.1,"downfall":0.2,"effects":{"water_color":1}}"#,
    );
    write_json(
        &pack,
        "data/test/tags/worldgen/biome/replaced.json",
        r#"{"replace":true,"values":["test:pack_biome"]}"#,
    );
    let set = RegistrySet::load(&[pack], test_base).expect("load");
    let tag = set.biome_tag("test:replaced").expect("tag");
    // replace:true wipes the (empty) base list; only the pack
    // biome remains.
    assert_eq!(tag.len(), 1);
    assert_eq!(tag[0], set.biome_id("test:pack_biome").unwrap());
}

#[test]
fn template_nbt_collected() {
    // `StructureTemplateManager` reads `data/<ns>/structure/**.nbt`
    // (`StructureTemplateManager`), not the worldgen layers.
    let tmp = std::env::temp_dir().join("rs-registry-set-test-nbt");
    let pack = tmp.join("nbtpack");
    let _ = std::fs::remove_dir_all(&pack);
    std::fs::create_dir_all(pack.join("data/test/structure/nested")).expect("mkdir");
    std::fs::write(pack.join("data/test/structure/nested/temple.nbt"), b"\x0a\x00\x00")
        .expect("write nbt");
    // A `.nbt` under the worldgen registry directory is not a template.
    std::fs::create_dir_all(pack.join("data/test/worldgen/structure")).expect("mkdir");
    std::fs::write(pack.join("data/test/worldgen/structure/stray.nbt"), b"\x0a\x00\x00")
        .expect("write nbt");
    let set = RegistrySet::load(&[pack], test_base).expect("load");
    assert_eq!(
        set.template_nbt("test:nested/temple"),
        Some(&b"\x0a\x00\x00"[..])
    );
    assert_eq!(set.template_nbt("test:stray"), None);
    assert_eq!(set.template_nbt("test:missing"), None);
}

/// The real Terralith pack (from the pinned Modrinth
/// artifact) loads: every `worldgen/biome` doc parses, the
/// overlay's biome id list is the sorted union of vanilla
/// and terralith ids, and pack biomes carry encoded SNBT.
#[test]
fn real_terralith_pack_loads() {
    let pack = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../run/datapacks/Terralith_26.2_v2.6.4");
    if !pack.is_dir() {
        // Pack not extracted in this checkout — skip.
        return;
    }
    // Empty base: the overlay still unions pack ids over the
    // full static vanilla biome list (the synced table).
    let set = RegistrySet::load(&[pack], |_| Vec::new()).expect("load");
    // Terralith adds ~894 biomes; the overlay must have more
    // entries than vanilla's static list.
    let vanilla_count = synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:worldgen/biome")
        .unwrap()
        .entries
        .len();
    let overlaid = set.synced_registry("minecraft:worldgen/biome").unwrap();
    assert!(overlaid.entries.len() > vanilla_count, "overlay grew");
    // A known terralith biome resolves to a valid id and its
    // SNBT is encoded (not empty).
    if let Some(id) = set.biome_id("terralith:amber_lake") {
        let snbt = &overlaid.data[id as usize];
        assert!(!snbt.is_empty(), "amber_lake SNBT empty");
        assert!(snbt.contains("temperature:"), "no climate: {snbt}");
    }
    // The id list is sorted by (path, namespace).
    let mut sorted = overlaid.entries.clone();
    sorted.sort_by(|a, b| {
        let (a_ns, a_path) = a.split_once(':').unwrap_or(("minecraft", a));
        let (b_ns, b_path) = b.split_once(':').unwrap_or(("minecraft", b));
        a_path.cmp(b_path).then_with(|| a_ns.cmp(b_ns))
    });
    assert_eq!(sorted, overlaid.entries, "overlay not in identifier order");
}

/// The static synced biome list is already in Identifier order
/// (the extractor guarantees it), so re-sorting by
/// (path, namespace) is a no-op — the invariant the overlay's
/// sorted union relies on.
#[test]
fn identifier_order_path_then_namespace() {
    let set = RegistrySet::vanilla();
    let entries = &set
        .synced_registry("minecraft:worldgen/biome")
        .unwrap()
        .entries;
    let mut reference = entries.clone();
    reference.sort_by(|a, b| {
        let (a_ns, a_path) = a.split_once(':').unwrap_or(("minecraft", a));
        let (b_ns, b_path) = b.split_once(':').unwrap_or(("minecraft", b));
        a_path.cmp(b_path).then_with(|| a_ns.cmp(b_ns))
    });
    assert_eq!(reference, *entries);
}

#[test]
fn optional_biome_tag_entries_include_present_and_skip_missing() {
    let tmp = std::env::temp_dir().join("rs-registry-set-test-optional-tag");
    let pack = tmp.join("optpack");
    let _ = std::fs::remove_dir_all(&pack);
    write_json(
        &pack,
        "data/test/worldgen/biome/present_biome.json",
        r##"{"has_precipitation":true,"temperature":0.6,"downfall":0.5,"effects":{"water_color":"#3f76e4"},"attributes":{"minecraft:visual/sky_color":"#78a7ff"}}"##,
    );
    write_json(
        &pack,
        "data/test/tags/worldgen/biome/opt.json",
        r#"{"replace":false,"values":[{"id":"test:present_biome","required":false},{"id":"test:missing_biome","required":false}]}"#,
    );
    write_json(
        &pack,
        "data/test/dimension_type/custom_sky.json",
        r##"{"has_fixed_time":true,"has_skylight":true,"has_ceiling":false,"has_ender_dragon_fight":false,"coordinate_scale":2.0,"min_y":0,"height":256,"logical_height":256,"infiniburn":"#minecraft:infiniburn_overworld","ambient_light":0.1,"monster_spawn_block_light_limit":7,"monster_spawn_light_level":{"type":"minecraft:uniform","min_inclusive":0,"max_inclusive":7},"skybox":"end","cardinal_light":"nether","default_clock":"minecraft:overworld","timelines":"#minecraft:in_overworld"}"##,
    );

    let set = RegistrySet::load(&[pack], test_base).expect("load");
    let tag = set.biome_tag("test:opt").expect("opt tag");
    assert_eq!(tag, &[set.biome_id("test:present_biome").unwrap()]);

    let biome_reg = set.synced_registry("minecraft:worldgen/biome").unwrap();
    let idx = biome_reg.entries.iter().position(|e| e == "test:present_biome").unwrap();
    assert!(!biome_reg.from_vanilla_core[idx]);
    assert!(biome_reg.data[idx].contains("\"minecraft:visual/sky_color\":\"#78a7ff\""));

    let dt_reg = set.synced_registry("minecraft:dimension_type").unwrap();
    let dt_idx = dt_reg.entries.iter().position(|e| e == "test:custom_sky").unwrap();
    assert!(!dt_reg.from_vanilla_core[dt_idx]);
    let snbt = &dt_reg.data[dt_idx];
    assert!(snbt.contains("skybox:\"end\""), "flat string skybox: {snbt}");
    assert!(snbt.contains("cardinal_light:\"nether\""), "flat string cardinal_light: {snbt}");
    assert!(snbt.contains("monster_spawn_block_light_limit:7"), "root monster_spawn_block_light_limit: {snbt}");
    assert!(snbt.contains("default_clock:\"minecraft:overworld\""), "default_clock: {snbt}");
    assert!(!snbt.contains("monster_settings:"), "must not emit nested monster_settings: {snbt}");
}

#[test]
fn invalid_pack_biome_returns_load_error() {
    let tmp = std::env::temp_dir().join("rs-registry-set-test-bad-biome");
    let pack = tmp.join("badpack");
    let _ = std::fs::remove_dir_all(&pack);
    write_json(
        &pack,
        "data/test/worldgen/biome/broken.json",
        r#"{"has_precipitation":true,"temperature":0.5,"downfall":0.5,"effects":{}}"#,
    );
    let err = RegistrySet::load(&[pack], test_base).err().expect("missing water_color must error");
    assert!(err.contains("water_color"), "error should mention water_color: {err}");
}
