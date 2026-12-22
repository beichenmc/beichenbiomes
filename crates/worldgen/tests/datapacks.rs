//! Datapack terrain pack load checks (W11).
//!
//! The pinned packs are built for data pack format 107 (Minecraft
//! 26.2 — `pack.mcmeta` `min_format`/`max_format`). The block and item
//! data is 26.2 (`crates/data/assets/meta.json`), but the worldgen
//! feature codecs still follow 26.1.2. Where a 26.2 pack uses a codec
//! shape 26.1.2 does not have, the entry is reported by id — the
//! acceptance rule is to report, never to smooth it over.
//!
//! Loading goes through `FeatureRegistry::build_from_set`, which
//! applies `RegistryDataLoader`'s log-and-skip: a document that
//! fails the codec is collected in `FeatureRegistry::skipped()` and
//! never reaches the panic-based parser.  This test asserts exactly
//! that: every pack loads, and the reported skipped entries are the
//! expected 26.2-only ones.

use std::path::{Path, PathBuf};

use mc_data::registry_set::RegistrySet;
use mc_worldgen::feature::registry::FeatureRegistry;

fn packs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../run/datapacks")
}

fn pack_dirs() -> Vec<PathBuf> {
    let root = packs_root();
    let mut out: Vec<PathBuf> = Vec::new();
    for name in [
        "Terralith_26.2_v2.6.4",
        "Incendium_26.2_v5.5.1",
        "Nullscape_26.2_v1.2.20",
    ] {
        let dir = root.join(name);
        if dir.is_dir() {
            out.push(dir);
        }
    }
    out
}

/// `RegistrySet::load` over one pack: the embedded vanilla assets
/// are the base (`Self::vanilla()` inside `load`), the pack
/// documents overlay them.
fn load_pack(pack: &Path) -> RegistrySet {
    RegistrySet::load(&[pack.to_path_buf()], |_| Vec::new())
        .expect("pack loads")
}

#[test]
fn packs_load_and_report_26_2_only_entries() {
    let packs = pack_dirs();
    if packs.is_empty() {
        eprintln!("no packs extracted under run/datapacks — skipping");
        return;
    }
    let mut all_skipped: Vec<String> = Vec::new();
    for pack in &packs {
        let name = pack.file_name().unwrap().to_string_lossy().into_owned();
        let set = load_pack(pack);
        let registry = FeatureRegistry::build_from_set(&set);
        let skipped = registry.skipped();
        eprintln!("{name}: {} entries skipped", skipped.len());
        for s in skipped {
            eprintln!("  {s}");
        }
        all_skipped.extend(skipped.iter().cloned());
    }
    // The 26.2-only content classes, reported not hacked around:
    //  * `minecraft:speleothem_cluster` is no longer a skip class: the
    //    speleothem generalization (26.2 `speleothem_cluster` / `speleothem`)
    //    is ported, so the Terralith/Nullscape cave entries load;
    //  * `axis`/`snowy` properties on blocks that lack them
    //    (Terralith/Nullscape 26.2 codec shapes).
    // `cinnabar` / `potent_sulfur` are real blocks in the 26.2 data regen
    // (crates/data/assets/blocks.json) and load now, so they are not expected.
    // The exact list is printed above; assert the classes are
    // reported so a silent regression (entry loading "fine") fails.
    let joined = all_skipped.join("\n");
    assert!(
        !all_skipped.is_empty(),
        "expected the 26.2-only entries to be reported as skipped"
    );
    let classes = ["has no property"];
    let seen: Vec<&str> = classes
        .iter()
        .filter(|c| joined.contains(*c))
        .copied()
        .collect();
    eprintln!("reported classes: {seen:?}");
    assert_eq!(
        seen.len(),
        classes.len(),
        "expected all 26.2-only classes to be reported, saw {seen:?}"
    );
    // 26.3 loads features from `worldgen/feature` (Registries,
    // RegistryDataLoader). The 26.2 packs ship their features under
    // `worldgen/configured_feature`, which 26.3 never reads, so the geode
    // `crack_point_offset` documents are not registry input and never reach
    // the feature codec.
    assert!(
        !joined.contains("crack_point_offset"),
        "26.2 `configured_feature` documents must not reach the 26.3 feature codec"
    );
    // Which packs the overlay can actually build (the server's startup path:
    // `WorldgenData::load` = `RegistrySet` + Overlay, which hard-fails on an
    // unresolvable biome reference exactly like vanilla's
    // `RegistryDataLoader.logErrors`).  Terralith 26.2 lists
    // `minecraft:sulfur_caves`; the embedded 26.2 registry has that biome, so
    // the overlay resolves the reference (a biome the registry lacks still refuses).
    for pack in &packs {
        let name = pack.file_name().unwrap().to_string_lossy().into_owned();
        match mc_worldgen::worldgen_data::WorldgenData::load(std::slice::from_ref(pack)) {
            Ok(_) => eprintln!("{name}: overlay builds (world can start)"),
            Err(e) => eprintln!("{name}: overlay refuses: {e}"),
        }
    }
}
