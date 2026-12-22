//! Round 6 R6-14: a component this build cannot decode survives a load/save cycle.
//!
//! `ItemStack.CODEC` would reject the whole stack for one bad component; the port keeps the raw value on the
//! patch (`DataComponentPatch::opaque`) so a chest, a player inventory or a nested container never silently
//! loses it. Opaque components stay off the wire and out of the container-click hash.

use beichen_world::items_nbt::{items_from_be, items_to_be, stack_from_be, stack_from_nbt, stack_to_nbt};
use beichen_world::playerdata::{put_items, read_player_data, ENDER_SLOTS, INV_SLOTS};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, ItemStackTemplate, Slot};
use mc_protocol::{Decode, Encode};
use uuid::Uuid;

/// A `components` compound mixing every kind of key the typed codecs cannot read with two they can:
/// an id no registry has (a newer build or a mod), a known id whose value is malformed, a removal marker for
/// an unknown id, plus a readable `repair_cost` and a readable removal.
fn components() -> Compound {
    let mut future = Compound::new();
    future.put_int("charge", 7);
    future.put_str("mode", "fast");
    let mut c = Compound::new();
    c.put_int("minecraft:repair_cost", 3);
    c.insert("mymod:fancy", Tag::Compound(future));
    c.insert("minecraft:damage", Tag::String("not a number".into()));
    c.insert("!mymod:gone", Tag::Compound(Compound::new()));
    c.insert("!minecraft:max_stack_size", Tag::Compound(Compound::new()));
    c
}

fn stack_nbt(id: &str) -> Compound {
    let mut c = Compound::new();
    c.put_str("id", id);
    c.put_int("count", 2);
    c.insert("components", Tag::Compound(components()));
    c
}

fn unreadable_keys(patch: &DataComponentPatch) -> Vec<&str> {
    let mut keys: Vec<&str> = patch.opaque().iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_unstable();
    keys
}

const OPAQUE_KEYS: [&str; 3] = ["!mymod:gone", "minecraft:damage", "mymod:fancy"];

#[test]
fn a_stack_keeps_components_it_cannot_decode() {
    let stack = stack_from_nbt(&stack_nbt("minecraft:diamond_sword")).expect("the stack loads");
    assert_eq!(unreadable_keys(&stack.patch), OPAQUE_KEYS);
    assert!(stack.patch.get_named("repair_cost").is_some(), "the readable component is typed");
    assert_eq!(stack_to_nbt(&stack).get_compound("components"), Some(&components()));
}

#[test]
fn a_chest_slot_keeps_components_it_cannot_decode() {
    let mut entry = stack_nbt("minecraft:diamond_sword");
    entry.put_byte("Slot", 3);
    let mut be = Compound::new();
    be.insert("Items", Tag::List(mc_nbt::List::from_vec(vec![Tag::Compound(entry)])));

    let items = items_from_be(&be, 27);
    assert_eq!(unreadable_keys(&items[3].patch), OPAQUE_KEYS);

    let saved = items_to_be(&items);
    let out = saved.get_compound(0).expect("the slot is written back");
    assert_eq!(out.get_compound("components"), Some(&components()), "the chest rewrote its components");
    let (slot, again) = stack_from_be(&Tag::Compound(out.clone())).expect("the saved slot loads");
    assert_eq!(slot, 3);
    assert_eq!(again, items[3]);
}

#[test]
fn a_player_inventory_and_ender_chest_keep_components_they_cannot_decode() {
    let world = std::env::temp_dir().join(format!(
        "beichen-opaque-components-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    std::fs::create_dir_all(world.join("players/data")).expect("world dir");
    let uuid = Uuid::from_u128(0x0fac_e000_0000_0000_0000_0000_0000_0001);

    let sword = stack_from_nbt(&stack_nbt("minecraft:diamond_sword")).expect("sword");
    let pick = stack_from_nbt(&stack_nbt("minecraft:diamond_pickaxe")).expect("pickaxe");
    let mut inventory = vec![Slot(None); INV_SLOTS];
    inventory[0] = Slot(Some(sword.clone()));
    let mut ender = vec![Slot(None); ENDER_SLOTS];
    ender[5] = Slot(Some(pick.clone()));
    let mut root = Compound::new();
    put_items(&mut root, &ender, &inventory);
    let bytes = mc_nbt::write_gzip_named("", &root).expect("gzip playerdata");
    std::fs::write(world.join("players/data").join(format!("{uuid}.dat")), bytes).expect("write playerdata");

    // Load, then save what the server now holds: the second file must carry every component.
    let data = read_player_data(&world, &uuid);
    assert_eq!(data.inventory[0], Slot(Some(sword)), "inventory lost a component on load");
    assert_eq!(data.ender_items[5], Slot(Some(pick)), "ender chest lost a component on load");
    let mut resaved = Compound::new();
    put_items(&mut resaved, &data.ender_items, &data.inventory);
    for list in ["Inventory", "EnderItems"] {
        let entry = resaved.get_list(list).and_then(|l| l.get_compound(0)).unwrap_or_else(|| panic!("{list} entry"));
        assert_eq!(entry.get_compound("components"), Some(&components()), "{list} rewrote its components");
    }
    std::fs::remove_dir_all(&world).ok();
}

#[test]
fn a_nested_container_stack_keeps_components_it_cannot_decode() {
    let inner = stack_from_nbt(&stack_nbt("minecraft:diamond_sword")).expect("inner");
    let template = ItemStackTemplate { item: inner.item.0 as i32, count: inner.count, patch: inner.patch.clone() };
    let mut outer = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:shulker_box").expect("shulker box"),
        count: 1,
        patch: DataComponentPatch::default(),
    };
    assert!(outer.patch.set_named("container", DataComponent::ContainerContents(vec![Some(template)])));

    let back = stack_from_nbt(&stack_to_nbt(&outer)).expect("outer reloads");
    let Some(DataComponent::ContainerContents(slots)) = back.patch.get_named("container") else {
        panic!("container lost");
    };
    let nested = slots[0].as_ref().expect("nested template");
    assert_eq!(unreadable_keys(&nested.patch), OPAQUE_KEYS, "the nested stack lost components");
}

#[test]
fn opaque_components_stay_off_the_wire() {
    let stack = stack_from_nbt(&stack_nbt("minecraft:diamond_sword")).expect("sword");
    let mut plain = stack.clone();
    plain.patch = stack.patch.without_opaque();
    let (mut with, mut without) = (Vec::new(), Vec::new());
    stack.encode(&mut with);
    plain.encode(&mut without);
    assert_eq!(with, without, "an opaque component reached the wire");
    let decoded = Slot::decode(&mut with.as_slice()).expect("decodes");
    assert!(decoded.0.expect("stack").patch.opaque().is_empty());
}

#[test]
fn a_typed_write_replaces_the_opaque_entry_of_the_same_component() {
    let mut stack = stack_from_nbt(&stack_nbt("minecraft:diamond_sword")).expect("sword");
    assert!(stack.patch.set_named("damage", DataComponent::Int(5)));
    assert_eq!(unreadable_keys(&stack.patch), ["!mymod:gone", "mymod:fancy"]);
    let comps = stack_to_nbt(&stack);
    assert_eq!(comps.get_compound("components").and_then(|c| c.get_int("minecraft:damage")), Some(5));
}
