//! 26.3 chunk palette shapes. Each palette in `fixtures/palette_26_3.json` is copied from a
//! 26.3 reference region (`features-20260930`, `r.3.3`, DataVersion 5023). The test rebuilds the
//! states, writes them with `chunk_to_nbt`, and requires the written palette to hold the same
//! entries in the same shapes (bare id strings, `{"": id}` wrappers, `{id, properties}`).
//! Reading the written chunk back must give the same block states.

use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Tag;
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::{chunk_from_nbt, chunk_to_nbt, DATA_VERSION};
use serde_json::{Map, Value};

const FIXTURE: &str = include_str!("fixtures/palette_26_3.json");

/// 26.4.1 `world_version` (`.vanilla/version.json`) and the reference regions' DataVersion.
const WORLD_VERSION_26_3: i32 = 5141;

/// A written palette tag as the reference JSON shape: strings and compounds only.
fn tag_json(tag: &Tag) -> Value {
    match tag {
        Tag::String(s) => Value::String(s.clone()),
        Tag::Compound(c) => Value::Object(
            c.iter().map(|(k, v)| (k.to_string(), tag_json(v))).collect::<Map<String, Value>>(),
        ),
        other => panic!("unexpected palette tag {other:?}"),
    }
}

/// Canonical text of a palette entry: compound keys sorted (NBT compounds are unordered, and
/// vanilla's property order is not part of the shape).
fn canon(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let body: Vec<String> = keys.iter().map(|k| format!("{:?}:{}", k, canon(&o[*k]))).collect();
            format!("{{{}}}", body.join(","))
        }
        other => other.to_string(),
    }
}

/// The block state a fixture palette entry names.
fn entry_state(entry: &Value) -> BlockState {
    match entry {
        Value::String(id) => state_from_name_and_props(id, &[]).unwrap_or_else(|| panic!("{id}")),
        Value::Object(o) => {
            let id = o
                .get("id")
                .or_else(|| o.get(""))
                .and_then(Value::as_str)
                .expect("palette entry id");
            let props: Vec<(String, String)> = o
                .get("properties")
                .and_then(Value::as_object)
                .map(|p| {
                    p.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().expect("property value").to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let refs: Vec<(&str, &str)> = props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            state_from_name_and_props(id, &refs).unwrap_or_else(|| panic!("{id} {refs:?}"))
        }
        other => panic!("palette entry {other}"),
    }
}

/// Position of the `i`-th state in section 0: one distinct column per entry.
fn slot(i: usize) -> BlockPos {
    BlockPos { x: (i % 16) as i32, y: 0, z: (i / 16) as i32 }
}

/// A chunk whose section 0 holds exactly `states`: every unset position takes `states[0]`,
/// so the section palette is the fixture palette (a fresh section would add air).
fn chunk_with(states: &[BlockState]) -> Chunk {
    let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                chunk.set_block(BlockPos { x, y, z }, states[0]);
            }
        }
    }
    for (i, state) in states.iter().enumerate() {
        chunk.set_block(slot(i), *state);
    }
    chunk
}

#[test]
fn world_version_is_26_3() {
    assert_eq!(DATA_VERSION, WORLD_VERSION_26_3);
}

#[test]
fn written_palettes_match_the_26_3_reference_shapes() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture json");
    let mut checked = 0;
    for group in ["string_only", "compound"] {
        for case in fixture[group].as_array().expect("group") {
            let palette = case["palette"].as_array().expect("palette");
            let states: Vec<BlockState> = palette.iter().map(entry_state).collect();

            let chunk = chunk_with(&states);
            let tag = chunk_to_nbt(&chunk);
            assert_eq!(tag.get("DataVersion"), Some(&Tag::Int(WORLD_VERSION_26_3)));

            let Some(Tag::List(sections)) = tag.get("sections") else { panic!("sections") };
            let section = sections
                .iter()
                .find_map(|s| match s {
                    Tag::Compound(c) if matches!(c.get("Y"), Some(Tag::Byte(0))) => Some(c),
                    _ => None,
                })
                .expect("section 0");
            let block_states = section.get_compound("block_states").expect("block_states");
            let Some(Tag::List(written)) = block_states.get("palette") else { panic!("palette") };

            let mut got: Vec<String> = written.iter().map(|t| canon(&tag_json(t))).collect();
            let mut want: Vec<String> = palette.iter().map(canon).collect();
            got.sort();
            want.sort();
            assert_eq!(got, want, "{group} palette of {}", case["chunk"]);

            let back = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
                .expect("parses")
                .expect("chunk present");
            for (i, state) in states.iter().enumerate() {
                assert_eq!(back.get_block(slot(i)), *state, "{group} entry {i}");
            }
            checked += 1;
        }
    }
    assert!(checked >= 4, "fixture covers both palette shapes");
}

#[test]
fn list_type_is_string_only_without_compounds() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture json");
    let case = &fixture["string_only"][0];
    let states: Vec<BlockState> = case["palette"].as_array().unwrap().iter().map(entry_state).collect();
    let tag = chunk_to_nbt(&chunk_with(&states));
    let Some(Tag::List(sections)) = tag.get("sections") else { panic!("sections") };
    for s in sections.iter() {
        let Tag::Compound(c) = s else { continue };
        let Some(bs) = c.get_compound("block_states") else { continue };
        if let Some(Tag::List(l)) = bs.get("palette") {
            let all_strings = l.iter().all(|t| matches!(t, Tag::String(_)));
            let all_compounds = l.iter().all(|t| matches!(t, Tag::Compound(_)));
            assert!(all_strings || all_compounds, "palette list mixes shapes");
        }
    }
}
