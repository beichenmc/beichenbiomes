//! Datapack structure templates, processor lists and jigsaw pools resolve through the
//! world's overlay, not the embedded registry (BMC-27).
//!
//! Vanilla reads `data/<ns>/structure/**.nbt` into the level's `StructureTemplateManager`
//!  and the packs' `worldgen/processor_list` and
//! `worldgen/template_pool` documents into the same registries the jigsaw placer uses
//! Each test builds a one-off pack under the temp dir.

use std::path::{Path, PathBuf};

use mc_data::math::ChunkPos;
use mc_worldgen::climate::Sampler;
use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::pool::{ProcessorSettings, StructurePoolElement};
use mc_worldgen::structure::registry::StructureRegistry;
use mc_worldgen::structure::{generate_start, GenerationContext, HeightAccessor, StructureRef};
use mc_worldgen::worldgen_data::WorldgenData;

fn load_house_nbt() -> Vec<u8> {
    let path = mc_data::resolve_asset_path(
        "worldgen/structure/village/plains/houses/plains_accessory_1.nbt",
        Some("crates/worldgen/assets/structure/village/plains/houses/plains_accessory_1.nbt"),
    )
    .unwrap_or_else(|e| panic!("missing plains_accessory_1.nbt runtime asset: {e}"));
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("reading `{}`: {e}", path.display()))
}

/// A fresh pack directory holding `files` (`(relative path, bytes)`).
fn make_pack(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bmc27-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, bytes) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("file parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write pack file");
    }
    dir
}

fn load_overlay(pack: &Path) -> WorldgenData {
    match WorldgenData::load(&[pack.to_path_buf()]) {
        Ok(data) => data,
        Err(e) => panic!("pack must load: {e}"),
    }
}

/// `data/test/structure/house.nbt` is the template `test:house`.
#[test]
fn pack_structure_nbt_is_found_by_the_overlay() {
    let house_nbt = load_house_nbt();
    let pack = make_pack("found", &[("data/test/structure/house.nbt", &house_nbt)]);
    let data = load_overlay(&pack);
    let template = data
        .structure_registry()
        .templates
        .get("test:house")
        .expect("pack template is in the overlay manager");
    assert_ne!(template.size(), (0, 0, 0), "the vanilla house template has a size");
    // The template is not a worldgen registry entry, so it is not a structure either.
    assert!(data.structure_registry().structure("test:house").is_none());
}

/// A malformed pack `.nbt` is a datapack load error naming the template, not a panic later on
/// a chunkgen worker.
#[test]
fn corrupt_pack_template_is_a_load_error() {
    let pack = make_pack("corrupt", &[("data/test/structure/broken.nbt", b"not an nbt file")]);
    match WorldgenData::load(&[pack]) {
        Ok(_) => panic!("a corrupt template must be refused at load"),
        Err(e) => assert!(e.contains("test:broken"), "error names the template: {e}"),
    }
}

/// `StructureTemplateManager.getOrCreate` answers an unknown id with an empty template
/// it does not fail.
#[test]
fn missing_template_id_is_an_empty_template() {
    let house_nbt = load_house_nbt();
    let pack = make_pack("missing", &[("data/test/structure/house.nbt", &house_nbt)]);
    let data = load_overlay(&pack);
    let template = data
        .structure_registry()
        .templates
        .get_or_create("test:no_such_template")
        .expect("unknown template id is an empty template, not an error");
    assert_eq!(template.size(), (0, 0, 0));
}

/// A pool element's `processors` id resolves against the overlay's processor lists, so a
/// pack-defined list applies to the pack's template.
#[test]
fn template_referenced_processor_list_resolves_through_overlay() {
    let house_nbt = load_house_nbt();
    let pool = br#"{"fallback":"minecraft:empty","elements":[{"element":{"element_type":"minecraft:single_pool_element","location":"test:house","processors":"test:proc","projection":"rigid"},"weight":1}]}"#;
    let proc_list = br#"{"processors":[{"processor_type":"minecraft:block_rot","integrity":0.5}]}"#;
    let pack = make_pack(
        "processors",
        &[
            ("data/test/structure/house.nbt", &house_nbt),
            ("data/test/worldgen/template_pool/pool.json", pool),
            ("data/test/worldgen/processor_list/proc.json", proc_list),
        ],
    );
    let data = load_overlay(&pack);
    let registry: &StructureRegistry = data.structure_registry();
    let pool = registry.pool("test:pool").expect("pack pool is in the overlay");
    let StructurePoolElement::Single(element) = &pool.elements[0].1 else {
        panic!("expected a single pool element");
    };
    assert!(matches!(&element.processors, ProcessorSettings::Id(id) if id == "test:proc"));
    assert_eq!(element.processors.processors(registry).len(), 1, "pack list resolves");
    // The embedded registry does not know the pack id: the lookup is per world, not global.
    assert!(mc_worldgen::structure::registry::global().processor_list("test:proc").is_none());
}

/// A jigsaw structure from a pack starts with the pack's pool: its start pieces come from the
/// overlaid `test:pool` and the pack template `test:house`.
#[test]
fn jigsaw_start_resolves_overlaid_pool() {
    let house_nbt = load_house_nbt();
    let structure = br#"{"type":"minecraft:jigsaw","biomes":"minecraft:plains","max_distance_from_center":80,"size":1,"spawn_overrides":{},"start_height":{"absolute":0},"start_pool":"test:pool","step":"surface_structures","terrain_adaptation":"none","use_expansion_hack":false}"#;
    let pool = br#"{"fallback":"minecraft:empty","elements":[{"element":{"element_type":"minecraft:single_pool_element","location":"test:house","projection":"rigid"},"weight":1}]}"#;
    let pack = make_pack(
        "jigsaw",
        &[
            ("data/test/structure/house.nbt", &house_nbt),
            ("data/test/worldgen/structure/village.json", structure),
            ("data/test/worldgen/template_pool/pool.json", pool),
        ],
    );
    let data = load_overlay(&pack);
    let registry = data.structure_registry();
    let entry = registry.structure("test:village").expect("pack structure is in the overlay");

    const SEED: i64 = 20260930;
    let generator = NoiseChunkGenerator::from_preset("minecraft:overworld");
    let height_accessor = HeightAccessor::new(-64, 384);
    let structure_ref = StructureRef {
        id: entry.id.clone(),
        terrain_adaptation: entry.terrain_adaptation(),
    };
    let mut pieces = 0;
    for cx in 0..8 {
        let chunk_pos = ChunkPos::new(cx, 0);
        let mut rs = RandomState::create("minecraft:overworld", SEED);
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
            valid_biome: &|_: u16| true,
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
            pieces += start.piece_container.pieces().len();
        }
    }
    assert!(pieces > 0, "a jigsaw start from the pack pool places its template");
}

/// A pack fossil feature naming a processor list the overlay does not have is a load error:
/// `FossilFeature` resolves its lists by id while placing and must never meet an unknown one.
#[test]
fn fossil_with_unknown_processor_list_is_a_load_error() {
    let house_nbt = load_house_nbt();
    let fossil = br#"{"type":"minecraft:fossil","fossil_structures":["test:house"],"overlay_structures":["test:house"],"fossil_processors":"test:missing_list","overlay_processors":"test:missing_list","max_empty_corners_allowed":4}"#;
    let pack = make_pack(
        "fossil-unknown",
        &[
            ("data/test/structure/house.nbt", &house_nbt),
            ("data/test/worldgen/feature/fossil.json", fossil),
        ],
    );
    match WorldgenData::load(&[pack]) {
        Ok(_) => panic!("an unknown fossil processor list must be refused at load"),
        Err(e) => assert!(e.contains("test:missing_list"), "error names the list: {e}"),
    }
}

/// A pack fossil whose lists resolve loads, and malformed fossil JSON is a load error rather
/// than a panic in the feature parser.
#[test]
fn fossil_lists_resolve_and_malformed_fossil_is_a_load_error() {
    let house_nbt = load_house_nbt();
    let proc_list = br#"{"processors":[{"processor_type":"minecraft:block_rot","integrity":0.5}]}"#;
    let fossil = br#"{"type":"minecraft:fossil","fossil_structures":["test:house"],"overlay_structures":["test:house"],"fossil_processors":"test:proc","overlay_processors":["test:proc"],"max_empty_corners_allowed":4}"#;
    let pack = make_pack(
        "fossil-ok",
        &[
            ("data/test/structure/house.nbt", &house_nbt),
            ("data/test/worldgen/processor_list/proc.json", proc_list),
            ("data/test/worldgen/feature/fossil.json", fossil),
        ],
    );
    let _ = load_overlay(&pack);

    let broken = br#"{"type":"minecraft:fossil","fossil_structures":"test:house","overlay_structures":["test:house"],"fossil_processors":"test:proc","overlay_processors":["test:proc"],"max_empty_corners_allowed":4}"#;
    let pack = make_pack("fossil-broken", &[("data/test/worldgen/feature/fossil.json", broken)]);
    match WorldgenData::load(&[pack]) {
        Ok(_) => panic!("a malformed fossil feature must be refused at load"),
        Err(e) => assert!(e.contains("fossil.json") || e.contains("worldgen/feature"), "error names the document: {e}"),
    }
}
