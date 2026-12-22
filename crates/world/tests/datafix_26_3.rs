//! Chunk DataFixers from the saved version up to 26.3 (`DataFixers.addFixers`). `datafix_chunk`
//! applies `MergeTerrainChunkStatusFix` (5013) to chunks saved before it.

use mc_nbt::{Compound, List, Tag};
use mc_world::chunk::HeightRange;
use mc_world::nbt_conv::{chunk_from_nbt, datafix_chunk};

fn chunk_tag(version: i32, status: &str, below_zero_target: Option<&str>) -> Compound {
    let mut tag = Compound::new();
    tag.put_int("DataVersion", version);
    tag.put_int("xPos", 0);
    tag.put_int("zPos", 0);
    tag.put_str("Status", status);
    tag.put_compound("Heightmaps", Compound::new());
    tag.put_compound("blending_data", Compound::new());
    let sections = [-4i8, -1, 0, 1]
        .iter()
        .map(|&y| {
            let mut sec = Compound::new();
            sec.put_byte("Y", y);
            let mut bs = Compound::new();
            bs.insert("palette", Tag::List(List(vec![Tag::String("minecraft:stone".into())])));
            sec.put_compound("block_states", bs);
            Tag::Compound(sec)
        })
        .collect();
    tag.put_list("sections", List(sections));
    if let Some(target) = below_zero_target {
        let mut retrogen = Compound::new();
        retrogen.put_str("target_status", target);
        tag.put_compound("below_zero_retrogen", retrogen);
    }
    tag
}

fn sections_with_block_states(tag: &Compound) -> Vec<i8> {
    let Some(Tag::List(list)) = tag.get("sections") else { panic!("sections") };
    list.iter()
        .filter_map(|s| match s {
            Tag::Compound(c) if c.get_compound("block_states").is_some() => c.get_byte("Y"),
            _ => None,
        })
        .collect()
}

#[test]
fn chunks_from_5013_and_later_are_untouched() {
    assert!(datafix_chunk(&chunk_tag(5013, "minecraft:noise", None)).is_none());
    assert!(datafix_chunk(&chunk_tag(5023, "minecraft:carvers", None)).is_none());
}

#[test]
fn carvers_status_becomes_terrain_and_keeps_its_data() {
    let fixed = datafix_chunk(&chunk_tag(4903, "minecraft:carvers", None)).expect("fixed");
    assert_eq!(fixed.get_str("Status"), Some("minecraft:terrain"));
    assert!(fixed.get_compound("Heightmaps").is_some());
    assert_eq!(sections_with_block_states(&fixed), vec![-4, -1, 0, 1]);
}

#[test]
fn intermediate_surface_chunk_loses_heightmaps_and_block_states() {
    let fixed = datafix_chunk(&chunk_tag(4903, "minecraft:surface", None)).expect("fixed");
    assert_eq!(fixed.get_str("Status"), Some("minecraft:biomes"));
    assert!(fixed.get_compound("Heightmaps").is_none());
    assert!(fixed.get_compound("blending_data").is_none());
    assert!(sections_with_block_states(&fixed).is_empty());
}

#[test]
fn noise_chunk_with_final_below_zero_target_keeps_sections_at_or_above_zero() {
    let tag = chunk_tag(4903, "minecraft:noise", Some("minecraft:carvers"));
    let fixed = datafix_chunk(&tag).expect("fixed");
    let retrogen = fixed.get_compound("below_zero_retrogen").expect("retrogen");
    assert_eq!(retrogen.get_str("target_status"), Some("minecraft:terrain"));
    assert_eq!(sections_with_block_states(&fixed), vec![0, 1]);
}

/// Loads every chunk of the saved 26.2 region file named by `BEICHEN_OLD_WORLD` (a region
/// directory, e.g. `run/worlds/oracle-copy/dimensions/minecraft/overworld/region`). Run with
/// `cargo test -p mc-world --test datafix_26_3 -- --ignored`.
#[test]
#[ignore = "needs a saved 26.2 region directory in BEICHEN_OLD_WORLD"]
fn saved_26_2_chunks_load() {
    let dir = std::env::var("BEICHEN_OLD_WORLD").expect("BEICHEN_OLD_WORLD");
    let mut loaded = 0usize;
    let mut versions = std::collections::BTreeMap::<i32, usize>::new();
    for entry in std::fs::read_dir(&dir).expect("region dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("mca") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read region");
        for index in 0..1024usize {
            let loc = u32::from_be_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap());
            if loc == 0 {
                continue;
            }
            let off = ((loc >> 8) as usize) * 4096;
            let len = u32::from_be_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
            let comp = bytes[off + 4];
            let data = &bytes[off + 5..off + 4 + len];
            let raw = match comp {
                2 => {
                    use std::io::Read;
                    let mut out = Vec::new();
                    flate2::read::ZlibDecoder::new(data).read_to_end(&mut out).expect("zlib");
                    out
                }
                other => panic!("compression {other} in {}", path.display()),
            };
            let (_name, root) = mc_nbt::read_named(&raw).expect("nbt");
            *versions.entry(root.get_int("DataVersion").unwrap_or(-1)).or_default() += 1;
            let chunk = chunk_from_nbt(&root, HeightRange::OVERWORLD)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
                .expect("chunk present");
            assert_eq!((chunk.pos.x, chunk.pos.z), (root.get_int("xPos").unwrap(), root.get_int("zPos").unwrap()));
            loaded += 1;
        }
    }
    println!("loaded {loaded} chunks, DataVersions {versions:?}");
    assert!(loaded > 0);
}

/// The 26.3 `ChunkStatus` ids (`ChunkStatus`, `EMPTY` ... `FULL`).
const STATUSES_26_3: [&str; 10] = [
    "minecraft:empty",
    "minecraft:structure_starts",
    "minecraft:structure_references",
    "minecraft:biomes",
    "minecraft:terrain",
    "minecraft:features",
    "minecraft:initialize_light",
    "minecraft:light",
    "minecraft:spawn",
    "minecraft:full",
];

/// Loads every chunk of a saved 26.2 (DataVersion 4790) region directory named by
/// `BEICHEN_UHC_WORLD` through the real chunk reader (`chunk_from_nbt` runs `datafix_chunk`), and
/// checks the fields the port reads after the 4790 to 5023 fixers:
/// - every status is a 26.3 `ChunkStatus` (`MergeTerrainChunkStatusFix`, 5013);
/// - no `minecraft:bed` block entity survives (26.3 has no bed block entity; `RemoveBlockEntityTagFix`, 4885);
/// - every raw `minecraft:decorated_pot` with coordinates loads, with its sherds
///   (`PotDecorationsBlockEntityUnflatteningFix`, 4996). Entries without `x`/`y`/`z` are not
///   counted: `BlockEntity.getPosFromTag` defaults them to the chunk corner, and a full chunk's
///   `LevelChunk.setBlockEntity` then drops an entry whose block there has no block entity
///   (`LevelChunk`), as the port's loader does.
///
/// Run with `cargo test -p mc-world --test datafix_26_3 -- --ignored uhc`.
#[test]
#[ignore = "needs a saved 4790 region directory in BEICHEN_UHC_WORLD"]
fn uhc_4790_region_loads_with_26_3_fixers() {
    let dir = std::env::var("BEICHEN_UHC_WORLD").expect("BEICHEN_UHC_WORLD");
    let (mut chunks, mut raw_pots, mut loaded_pots, mut raw_beds, mut loaded_beds) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut blended = 0usize;
    for entry in std::fs::read_dir(&dir).expect("region dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("mca") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read region");
        for index in 0..1024usize {
            let loc = u32::from_be_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap());
            if loc == 0 {
                continue;
            }
            let off = ((loc >> 8) as usize) * 4096;
            let len = u32::from_be_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
            let mut raw = Vec::new();
            {
                use std::io::Read;
                flate2::read::ZlibDecoder::new(&bytes[off + 5..off + 4 + len])
                    .read_to_end(&mut raw)
                    .expect("zlib");
            }
            let (_name, root) = mc_nbt::read_named(&raw).expect("nbt");
            assert_eq!(root.get_int("DataVersion"), Some(4790), "{}", path.display());
            if let Some(Tag::List(list)) = root.get("block_entities") {
                for entry in list.iter() {
                    let Tag::Compound(be) = entry else { continue };
                    match be.get_str("id") {
                        Some("minecraft:decorated_pot") if has_pos(be) => raw_pots += 1,
                        Some("minecraft:bed") => raw_beds += 1,
                        _ => {}
                    }
                }
            }
            let chunk = chunk_from_nbt(&root, HeightRange::OVERWORLD)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
                .expect("chunk present");
            assert!(
                STATUSES_26_3.contains(&chunk.status.as_str()),
                "{}: status {} is not a 26.3 ChunkStatus",
                path.display(),
                chunk.status
            );
            for (_, be) in &chunk.block_entities {
                match be.get_str("id") {
                    Some("minecraft:decorated_pot") => loaded_pots += 1,
                    Some("minecraft:bed") => loaded_beds += 1,
                    _ => {}
                }
            }
            // BlendingDataFix (4997) gives every non-skipped overworld status blending data; the
            // skip list is BlendingDataFix.
            let skipped = matches!(
                chunk.status.as_str(),
                "minecraft:empty" | "minecraft:structure_starts" | "minecraft:structure_references" | "minecraft:biomes"
            );
            assert_eq!(chunk.blending.is_some(), !skipped, "{}: status {}", path.display(), chunk.status);
            if let Some(b) = &chunk.blending {
                assert_eq!((b.min_section, b.max_section), (-4, 20), "{}", path.display());
                blended += 1;
            }
            chunks += 1;
        }
    }
    println!("uhc 4790: {chunks} chunks ({blended} with blending_data); decorated pots {raw_pots} raw -> {loaded_pots} loaded; beds {raw_beds} raw -> {loaded_beds} loaded");
    assert_eq!(loaded_beds, 0, "26.3 has no bed block entity");
    assert_eq!(loaded_pots, raw_pots, "every decorated pot with coordinates loads");
}

/// A block-entity entry with its `x`, `y` and `z` (`BlockEntity.getPosFromTag` reads them with
/// defaults; the port keeps only entries that have all three).
fn has_pos(be: &Compound) -> bool {
    be.get_int("x").is_some() && be.get_int("y").is_some() && be.get_int("z").is_some()
}

/// `BlendingDataFix` (4997) and the typed `blending_data` (BlendingData).
mod blending {
    use super::*;
    use mc_world::chunk::BlendingPacked;
    use mc_world::nbt_conv::chunk_to_nbt;

    fn span(tag: &Compound) -> Option<(i32, i32)> {
        chunk_from_nbt(tag, HeightRange::OVERWORLD)
            .expect("chunk")
            .expect("present")
            .blending
            .map(|b| (b.min_section, b.max_section))
    }

    #[test]
    fn full_chunk_from_before_4997_blends_over_the_whole_column() {
        // updateBlendingData(chunk, 384, -64): sections -4..20 (BlendingDataFix).
        assert_eq!(span(&chunk_tag(4790, "minecraft:full", None)), Some((-4, 20)));
        assert_eq!(span(&chunk_tag(4903, "minecraft:carvers", None)), Some((-4, 20)));
    }

    #[test]
    fn skipped_statuses_blend_only_through_their_retrogen_target() {
        // STATUSES_TO_SKIP_BLENDING (BlendingDataFix): biomes and earlier get none.
        assert_eq!(span(&chunk_tag(4790, "minecraft:biomes", None)), None);
        assert_eq!(span(&chunk_tag(4790, "minecraft:structure_starts", None)), None);
        // A below-zero retrogen whose target is a blended status blends the ground range 0..16.
        assert_eq!(
            span(&chunk_tag(4790, "minecraft:biomes", Some("minecraft:carvers"))),
            Some((0, 16)),
            "the 256-block range from y 0"
        );
    }

    #[test]
    fn only_the_overworld_gets_the_fixer() {
        let nether = HeightRange { min_y: 0, height: 256 };
        let chunk = chunk_from_nbt(&chunk_tag(4790, "minecraft:full", None), nether)
            .expect("chunk")
            .expect("present");
        assert!(chunk.blending.is_none(), "BlendingDataFix reads the overworld dimension only");
    }

    #[test]
    fn current_chunks_keep_their_blending_data_and_heights() {
        let mut tag = chunk_tag(5023, "minecraft:full", None);
        let mut b = Compound::new();
        b.put_int("min_section", -4);
        b.put_int("max_section", 20);
        b.insert("heights", Tag::List(List((0..16).map(|i| Tag::Float(i as f32 * 0.5)).collect())));
        tag.insert("blending_data", Tag::Compound(b));
        let chunk = chunk_from_nbt(&tag, HeightRange::OVERWORLD).expect("chunk").expect("present");
        let want = BlendingPacked {
            min_section: -4,
            max_section: 20,
            heights: Some((0..16).map(|i| i as f32 * 0.5).collect()),
            extra: Compound::new(),
        };
        assert_eq!(chunk.blending, Some(want.clone()));
        let saved = chunk_to_nbt(&chunk);
        let again = chunk_from_nbt(&saved, HeightRange::OVERWORLD).expect("chunk").expect("present");
        assert_eq!(again.blending, Some(want), "the round trip keeps the packed data");
        assert!(saved.get_compound("blending_data").is_some(), "written back as blending_data");
    }

    #[test]
    fn a_heights_list_of_the_wrong_length_reads_as_no_blending_data() {
        let mut tag = chunk_tag(5023, "minecraft:full", None);
        let mut b = Compound::new();
        b.put_int("min_section", -4);
        b.put_int("max_section", 20);
        b.insert("heights", Tag::List(List(vec![Tag::Float(1.0)])));
        tag.insert("blending_data", Tag::Compound(b));
        assert_eq!(span(&tag), None, "validateArraySize: 16 heights or none");
    }
}
