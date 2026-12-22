//! Fingerprint of every table `mc-data` decodes from its embedded blob.
//!
//! Each `GOLDEN_*` is an FNV-1a 64 over the `Debug` text (or value) that one
//! family of public accessors returns, captured on the single-blob layout. How
//! the tables are packed into the binary must leave every golden unchanged.

use std::fmt::Debug;

use mc_data::block::{Block, BlockState};
use mc_data::block_transformer;
use mc_data::entity::{self, EntityType};
use mc_data::item::Item;
use mc_data::lang;
use mc_data::registry;
use mc_data::synced;
use mc_data::tags;

// Bumped 2026-11-22 for the `sturdy_rigid_faces` field added to `BlockStatePhysics`
// (SupportType.RIGID bits appended to the 43-byte physics row): the derived `Debug`
// text hashes the new field name, so the fingerprint changed even though every
// pre-existing column is byte-identical to 55212eb43's blocks.json (verified by
// diffing `sturdy`, `sturdy_center` and all other old state columns).
// Bumped 2026-11-23 for the `collision_faces` byte (redparity3, the collision-shape UP
// face SeaPickleBlock.mayPlaceOn reads): with `, collision_faces: N` cut from the physics
// `Debug` text of all 35,723 states the fingerprint is the previous golden
// 2762580059106667994 exactly, so no older column changed.
// Repinned for 26.4 assets.
const GOLDEN_BLOCK_STATE: u64 = 1000122989417111407;
const GOLDEN_BLOCK_RECORDS: u64 = 10335612708602851412;
const GOLDEN_ITEMS: u64 = 8573069370199065576;
const GOLDEN_ENTITIES: u64 = 2303068346820964715;
const GOLDEN_REGISTRIES: u64 = 4181036930039800011;
const GOLDEN_SYNCED: u64 = 7056480085292023990;
const GOLDEN_TAGS: u64 = 315502372602220097;
const GOLDEN_LANG: u64 = 2162887877647754040;
const GOLDEN_BLOCK_TRANSFORMER: u64 = 13689765300692626565;

struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    /// Length-prefixed `Debug` text, so adjacent values cannot run together.
    fn put<T: Debug + ?Sized>(&mut self, value: &T) {
        let text = format!("{value:?}");
        self.bytes(&(text.len() as u64).to_le_bytes());
        self.bytes(text.as_bytes());
    }
}

/// State -> block, properties, shapes and physics (the const-decoded tables).
fn block_state_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for s in 0..BlockState::count() as u16 {
        let st = BlockState(s);
        h.put(&st.block().0);
        h.put(st.physics());
        h.put(&st.properties());
        h.put(st.collision_shape());
        h.put(st.outline_shape());
        h.put(st.occlusion_shape());
        for d in 0..6u8 {
            h.put(&(st.is_face_sturdy(d), st.is_face_center_sturdy(d)));
        }
    }
    h.0
}

/// Block records, names, default states, item links and property lookups.
fn block_records_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for b in 0..Block::count() as u16 {
        let blk = Block(b);
        h.put(blk.record());
        h.put(&blk.name());
        h.put(&blk.default_state().0);
        h.put(&blk.states());
        h.put(&blk.item().map(|i| i.0));
        h.put(&blk.block_entity_type());
        h.put(&Block::from_name(blk.name()).map(|x| x.0));
        for s in blk.states() {
            let st = BlockState(s);
            for (k, v) in st.properties() {
                h.put(&st.property(k));
                h.put(&st.with_property(k, v).map(|x| x.0));
            }
        }
    }
    for i in 0..Item::count() as u16 {
        h.put(&Block::by_item(Item(i)).map(|b| b.0));
    }
    h.0
}

fn items_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for i in 0..Item::count() as u16 {
        let it = Item(i);
        h.put(it.record());
        h.put(&it.max_stack_size());
        h.put(&it.components_snbt());
        h.put(&Item::from_name(it.name()).map(|x| x.0));
    }
    h.0
}

fn entities_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for e in 0..EntityType::count() as u16 {
        let et = EntityType(e);
        h.put(et.record());
        h.put(&(et.width().to_bits(), et.height().to_bits()));
        h.put(&EntityType::from_name(et.name()).map(|x| x.0));
        h.put(&(entity::is_monster(et.name()), entity::is_enemy(et.name()), entity::is_animal(et.name())));
    }
    h.0
}

fn registries_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for table in registry::ALL.iter() {
        h.put(table);
        h.put(&registry::registry_table(table.name).map(|t| t.name));
        for &(name, id) in table.entries_by_name {
            h.put(&registry::protocol_id(table.name, name));
            h.put(&registry::entry_name(table.name, id));
        }
    }
    h.0
}

fn synced_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for (name, entries) in synced::REGISTRIES.iter() {
        h.put(&(name, entries));
    }
    for reg in synced::ALL.iter() {
        h.put(reg);
        for &e in reg.entries {
            h.put(&synced::entry_id(reg.name, e));
        }
    }
    h.put(&synced::biome_id("minecraft:plains"));
    h.0
}

fn tags_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for reg in tags::ALL.iter() {
        h.put(reg);
        for &(tag, _) in reg.tags {
            h.put(&tags::get(reg.name, tag));
            h.put(&tags::sorted(reg.name, tag));
            if reg.name == "minecraft:block" {
                for id in 0..Block::count() as u16 {
                    h.put(&tags::block_contains(tag, id));
                }
            }
            if reg.name == "minecraft:item" {
                for id in 0..Item::count() as u16 {
                    h.put(&tags::item_contains(tag, id));
                }
            }
        }
    }
    h.0
}

/// Every key of the vanilla `en_us` table, plus two misses.
fn lang_fingerprint() -> u64 {
    let path = mc_data::resolve_asset_path("data/en_us.json", Some("crates/data/assets/en_us.json"))
        .expect("resolve en_us.json");
    let text = std::fs::read_to_string(path).expect("read en_us.json");
    let json: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text).expect("parse en_us.json");
    let mut h = Fnv::new();
    for key in json.keys() {
        h.put(&lang::en_us(key));
    }
    h.put(&lang::en_us("no.such.key"));
    h.put(&lang::en_us(""));
    h.0
}

fn block_transformer_fingerprint() -> u64 {
    let mut h = Fnv::new();
    for (name, t) in block_transformer::all() {
        h.put(name);
        h.put(t);
    }
    for name in block_transformer::names() {
        h.put(&block_transformer::get(name).is_some());
    }
    h.0
}

#[test]
fn block_state_tables_are_unchanged() {
    assert_eq!(block_state_fingerprint(), GOLDEN_BLOCK_STATE);
}

#[test]
fn block_records_are_unchanged() {
    assert_eq!(block_records_fingerprint(), GOLDEN_BLOCK_RECORDS);
}

#[test]
fn items_are_unchanged() {
    assert_eq!(items_fingerprint(), GOLDEN_ITEMS);
}

#[test]
fn entities_are_unchanged() {
    assert_eq!(entities_fingerprint(), GOLDEN_ENTITIES);
}

#[test]
fn registries_are_unchanged() {
    assert_eq!(registries_fingerprint(), GOLDEN_REGISTRIES);
}

#[test]
fn synced_registries_are_unchanged() {
    assert_eq!(synced_fingerprint(), GOLDEN_SYNCED);
}

#[test]
fn tags_are_unchanged() {
    assert_eq!(tags_fingerprint(), GOLDEN_TAGS);
}

#[test]
fn lang_is_unchanged() {
    assert_eq!(lang_fingerprint(), GOLDEN_LANG);
}

#[test]
fn block_transformers_are_unchanged() {
    assert_eq!(block_transformer_fingerprint(), GOLDEN_BLOCK_TRANSFORMER);
}

/// Components live in their own section: the record's accessor and `Item`'s agree for
/// every item, and the id and name lookups reach the same row.
#[test]
fn item_components_split_is_consistent() {
    for i in 0..Item::count() as u16 {
        let it = Item(i);
        let rec = it.record();
        assert_eq!(rec.id, i);
        assert_eq!(rec.components_snbt(), it.components_snbt());
        assert_eq!(Item::from_name(rec.name), Some(it));
    }
}

/// `ItemRecord`'s `Debug` text is the field list the items golden hashes, components last.
#[test]
fn item_record_debug_lists_components_last() {
    for i in 0..Item::count() as u16 {
        let rec = Item(i).record();
        let expected = format!(
            "ItemRecord {{ id: {:?}, name: {:?}, max_stack_size: {:?}, components_snbt: {:?} }}",
            rec.id,
            rec.name,
            rec.max_stack_size,
            rec.components_snbt()
        );
        assert_eq!(format!("{rec:?}"), expected);
    }
}
