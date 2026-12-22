//! `BlockState.CODEC` over NBT at 26.3 (`BlockState`, `StateHolder.codec`
//! `StateHolder`): the default state of a block is its bare id; any other
//! state is `{id, properties}`. The 26.2 `{Name, Properties}` map is still read.

use mc_data::block::{block_state_from_tag, block_state_to_tag, state_from_name_and_props, Block};
use mc_nbt::{Compound, Tag};

#[test]
fn default_state_is_the_bare_id() {
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    match block_state_to_tag(stone) {
        Tag::String(id) => assert_eq!(id, "minecraft:stone"),
        other => panic!("expected a bare id, got {other:?}"),
    }
}

#[test]
fn non_default_state_round_trips_as_id_and_properties() {
    let state = state_from_name_and_props("minecraft:oak_stairs", &[("facing", "east")]).unwrap();
    let tag = block_state_to_tag(state);
    let Tag::Compound(c) = &tag else {
        panic!("expected {{id, properties}}, got {tag:?}");
    };
    assert_eq!(c.get_str("id"), Some("minecraft:oak_stairs"));
    let props = c.get_compound("properties").expect("properties compound");
    assert_eq!(props.get_str("facing"), Some("east"));
    assert!(c.get_str("Name").is_none());
    assert_eq!(block_state_from_tag(&tag).map(|s| s.0), Some(state.0));
}

#[test]
fn bare_id_round_trips() {
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    let tag = block_state_to_tag(stone);
    assert_eq!(block_state_from_tag(&tag).map(|s| s.0), Some(stone.0));
}

#[test]
fn reads_the_26_2_name_properties_shape() {
    let mut props = Compound::new();
    props.put_str("facing", "east");
    let mut c = Compound::new();
    c.put_str("Name", "minecraft:oak_stairs");
    c.insert("Properties", Tag::Compound(props));
    let expected = state_from_name_and_props("minecraft:oak_stairs", &[("facing", "east")]).unwrap();
    assert_eq!(block_state_from_tag(&Tag::Compound(c)).map(|s| s.0), Some(expected.0));
}

#[test]
fn unknown_block_is_none() {
    let mut c = Compound::new();
    c.put_str("id", "minecraft:not_a_block");
    assert!(block_state_from_tag(&Tag::Compound(c)).is_none());
}
