//! DataFixers 4672..5023 through the load points: a DataVersion 4671 chunk (the Java UHC lobby
//! version) read by the public chunk loader, a 4671 entity file and a 4671 player file.
//! Expected values are the vanilla fixer results; `mc_world/src/datafix.rs` cites each fixer.
//! The chunk and entity asserts read the stored NBT the loader returns (the fixed compound), so they
//! do not depend on the item codec.

use beichen_world::entityio::parse_entities;
use beichen_world::items_nbt::items_from_be;
use beichen_world::playerdata::read_player_data;
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, DATA_VERSION, chunk_from_nbt, chunk_to_nbt};
use uuid::Uuid;

/// `minecraft:filled_map` with a mansion explorer marker and its legacy name, as 26.1 stored it.
fn legacy_mansion_map(slot: i8) -> Tag {
    let mut marker = Compound::new();
    marker.put_str("type", "minecraft:mansion");
    marker.put_double("x", 0.0);
    marker.put_double("z", 0.0);
    marker.put_float("rotation", 0.0);
    let mut decorations = Compound::new();
    decorations.put_compound("+", marker);
    let mut name = Compound::new();
    name.put_str("translate", "filled_map.mansion");
    let mut components = Compound::new();
    components.put_compound("minecraft:map_decorations", decorations);
    components.put_compound("minecraft:item_name", name);
    let mut stack = Compound::new();
    stack.put_byte("Slot", slot);
    stack.put_str("id", "minecraft:filled_map");
    stack.put_int("count", 1);
    stack.put_compound("components", components);
    Tag::Compound(stack)
}

/// A stack `{Slot, id, count}` with an optional component compound.
fn stack_entry(slot: i8, id: &str, components: Option<Compound>) -> Tag {
    let mut stack = Compound::new();
    stack.put_byte("Slot", slot);
    stack.put_str("id", id);
    stack.put_int("count", 1);
    if let Some(components) = components {
        stack.put_compound("components", components);
    }
    Tag::Compound(stack)
}

/// A chest with three stacks: a pre-5012 explorer map id, a 26.1 filled map with a mansion marker, and a
/// sword with the pre-5007 `swing_animation` component.
fn lobby_chest() -> Tag {
    let mut swing = Compound::new();
    swing.put_str("type", "whack");
    swing.put_int("duration", 6);
    let mut sword_components = Compound::new();
    sword_components.put_compound("minecraft:swing_animation", swing);

    let mut be = Compound::new();
    be.put_str("id", "minecraft:chest");
    be.put_int("x", 35);
    be.put_int("y", 64);
    be.put_int("z", -45);
    be.insert(
        "Items",
        Tag::List(List::from_vec(vec![
            stack_entry(0, "minecraft:woodland_explorer_map", None),
            legacy_mansion_map(1),
            stack_entry(2, "minecraft:diamond_sword", Some(sword_components)),
        ])),
    );
    Tag::Compound(be)
}

/// A chunk compound at `version` holding `block_entities`, built from an empty chunk.
fn chunk_at(version: i32, block_entities: Vec<Tag>) -> Compound {
    let chunk = Chunk::new(ChunkPos { x: 2, z: -3 }, HeightRange::OVERWORLD);
    let mut tag = chunk_to_nbt(&chunk);
    tag.put_int("DataVersion", version);
    tag.insert("block_entities", Tag::List(List::from_vec(block_entities)));
    tag
}

/// The `Items` entries of the loaded chest, as stored.
fn stored_items(be: &Compound) -> &List {
    be.get_list("Items").expect("Items")
}

fn entry(list: &List, i: usize) -> &Compound {
    list.get_compound(i).expect("stack entry")
}

/// The public chunk loader at DataVersion 4671: the chest's explorer maps become woodland mansion maps
/// (`ExplorerMapItemFix` 5008 then `ItemRenameFix` 5012), the legacy item name is dropped, and the swing
/// component is split into attack and interact (`SwingAnimationComponentSplitFix` 5007).
#[test]
fn chunk_at_4671_renames_explorer_maps_and_splits_swing_animation() {
    let tag = chunk_at(4671, vec![lobby_chest()]);
    let loaded = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
        .expect("load")
        .expect("chunk with a status");
    assert_eq!(loaded.block_entities.len(), 1);
    let be = &loaded.block_entities[0].1;

    // Stored NBT: the fixed compound the loader keeps.
    let stored = stored_items(be);
    assert_eq!(
        entry(stored, 0).get_str("id"),
        Some("minecraft:woodland_mansion_map")
    );
    assert_eq!(
        entry(stored, 1).get_str("id"),
        Some("minecraft:woodland_mansion_map")
    );
    let map_components = entry(stored, 1)
        .get_compound("components")
        .expect("components");
    assert!(
        map_components.get("minecraft:item_name").is_none(),
        "the legacy filled_map.mansion name goes"
    );
    let sword = entry(stored, 2)
        .get_compound("components")
        .expect("components");
    assert!(sword.get("minecraft:swing_animation").is_none());
    let attack = sword
        .get("minecraft:attack_animation")
        .expect("attack_animation");
    assert_eq!(sword.get("minecraft:interact_animation"), Some(attack));

    // Item view: the ids are 26.3 items.
    let items = items_from_be(be, 27);
    assert_eq!(items[0].item.name(), "minecraft:woodland_mansion_map");
    assert_eq!(items[1].item.name(), "minecraft:woodland_mansion_map");
    assert_eq!(items[2].item.name(), "minecraft:diamond_sword");
}

/// `DataFixers` keys run only below their version: at DataVersion 5023 the same chest is read as stored.
/// The explorer id is not a 26.3 item, so `items_from_be` drops that stack, and the sword keeps its
/// swing component.
#[test]
fn chunk_at_current_version_is_read_as_stored() {
    let tag = chunk_at(DATA_VERSION, vec![lobby_chest()]);
    let loaded = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
        .expect("load")
        .expect("chunk with a status");
    let be = &loaded.block_entities[0].1;

    let stored = stored_items(be);
    assert_eq!(
        entry(stored, 0).get_str("id"),
        Some("minecraft:woodland_explorer_map")
    );
    assert!(
        entry(stored, 2)
            .get_compound("components")
            .is_some_and(|c| c.get("minecraft:swing_animation").is_some())
    );

    let items = items_from_be(be, 27);
    assert!(
        items[0].is_empty(),
        "woodland_explorer_map is not a 26.3 item, so the stack is dropped"
    );
}

/// `VillagerSetVillagerDataFinalized` (4763) on an entity file at DataVersion 4671. The explorer map held
/// by the villager's `Inventory` takes the same item fixes as a chest's.
#[test]
fn entity_file_at_4671_fixes_villagers_and_held_items() {
    let mut villager = Compound::new();
    villager.put_str("id", "minecraft:villager");
    villager.insert(
        "Inventory",
        Tag::List(List::from_vec(vec![legacy_mansion_map(0)])),
    );
    let mut file = Compound::new();
    file.put_int("DataVersion", 4671);
    file.put_int_array("Position", vec![2, -3]);
    file.insert(
        "Entities",
        Tag::List(List::from_vec(vec![Tag::Compound(villager)])),
    );

    let entities = parse_entities(&file, ChunkPos { x: 2, z: -3 }).expect("parse");
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0].get_byte("VillagerDataFinalized"), Some(1));
    let Some(Tag::List(inventory)) = entities[0].get("Inventory") else {
        panic!("inventory")
    };
    assert_eq!(
        entry(inventory, 0).get_str("id"),
        Some("minecraft:woodland_mansion_map")
    );
}
/// The player load point: `EnderItems` of a DataVersion 4671 `players/data/<uuid>.dat` takes the item fixes.
#[test]
fn player_file_at_4671_fixes_ender_chest_stacks() {
    let dir = std::env::temp_dir().join(format!(
        "datafix26x-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let uuid = Uuid::from_u128(0x4671_0000_0000_0000_0000_0000_0000_0001);
    std::fs::create_dir_all(dir.join("players/data")).expect("player data dir");

    let mut root = Compound::new();
    root.put_int("DataVersion", 4671);
    root.insert(
        "EnderItems",
        Tag::List(List::from_vec(vec![legacy_mansion_map(0)])),
    );
    let bytes = mc_nbt::write_gzip_named("", &root).expect("encode");
    std::fs::write(dir.join("players/data").join(format!("{uuid}.dat")), bytes).expect("write");

    let data = read_player_data(&dir, &uuid);
    let ender = data.ender_items[0].0.as_ref().expect("ender slot 0");
    assert_eq!(ender.item.name(), "minecraft:woodland_mansion_map");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 26.4.1 schema 5141: a chunk saved at 5136 (26.4) has its stored `Heightmaps` cleared and
/// recomputed from block sections on load.
#[test]
fn chunk_at_5136_clears_and_recomputes_stale_heightmaps() {
    let mut chunk = Chunk::new(ChunkPos { x: 2, z: -3 }, HeightRange::OVERWORLD);
    let stone = mc_data::block::Block::from_name("minecraft:stone")
        .expect("stone block")
        .default_state();
    chunk.set_block(mc_data::math::BlockPos { x: 0, y: 70, z: 0 }, stone);
    let mut tag = chunk_to_nbt(&chunk);
    tag.put_int("DataVersion", 5136);

    // Corrupt every stored heightmap entry with an obviously bogus column height.
    let bogus = vec![0i64; 37];
    let mut bad_hm = Compound::new();
    for key in ["WORLD_SURFACE", "OCEAN_FLOOR", "MOTION_BLOCKING", "MOTION_BLOCKING_NO_LEAVES"] {
        bad_hm.put_long_array(key, bogus.clone());
    }
    tag.insert("Heightmaps", Tag::Compound(bad_hm));

    let loaded = chunk_from_nbt(&tag, HeightRange::OVERWORLD)
        .expect("load")
        .expect("full chunk");
    let y = loaded.heightmaps[mc_world::heightmap::HeightmapKind::WorldSurface as usize]
        .first_available(0, 0);
    assert_eq!(y, 71, "WORLD_SURFACE must be recomputed from stone at y=70");
}
