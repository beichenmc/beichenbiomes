//! Expanded entries (`ExpandableContainerBase.expandRaw`, `ExpandableContainerBase`).
//! `expand: true` on a `minecraft:tag` or `minecraft:loot_table` entry emits one leaf per member
//! (`TagEntry.addExpandedEntries`, `TagEntry`; `NestedLootTable.addExpandedEntries`,
//! `NestedLootTable`). Without `expand`, a holder-set list rolls every table
//! (`NestedLootTable.addUnexpandedEntry`, `NestedLootTable`). The container's
//! `modifier` wraps every leaf the entry emits (`LootPoolEntryContainer.adjustOutput`,
//! `LootPoolEntryContainer`).
//!
//! These expectations are derived from the vanilla source, not from a vanilla output oracle
//! (rule 20): they guard the port's behaviour, they do not compare against vanilla output.

use std::collections::BTreeSet;

use mc_data::item::Item;
use mc_loot::{eval_table, parse_table, LootContext};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

fn item_id(name: &str) -> u16 {
    Item::from_name(name).unwrap_or_else(|| panic!("{name} exists")).0
}

fn single_item_table(name: &str) -> Value {
    json!({"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": name}]}]})
}

/// `(item id, count)` of every stack, for each seed's roll of `table`.
fn rolls(table: &Value, seeds: std::ops::Range<u64>) -> Vec<Vec<(u16, i32)>> {
    let table = parse_table(table).unwrap();
    seeds
        .map(|seed| {
            eval_table(&table, &LootContext::default(), &mut StdRng::seed_from_u64(seed))
                .iter()
                .map(|stack| (stack.item.0, stack.count))
                .collect()
        })
        .collect()
}

/// `expand: true` on `#minecraft:creeper_drop_music_discs` (the one expanded tag in the corpus)
/// with a `set_count` modifier: each roll emits discs of one type, and the modifier's count wraps them.
#[test]
fn expanded_tag_applies_the_entry_modifier_to_the_item() {
    let table = json!({"pools": [{"rolls": 1, "entries": [{
        "type": "minecraft:tag",
        "expand": true,
        "items": "#minecraft:creeper_drop_music_discs",
        "modifier": [{"function": "minecraft:set_count", "count": 2}]
    }]}]});
    let mut discs = BTreeSet::new();
    for roll in rolls(&table, 0..40) {
        // Music discs do not stack, so the modifier's two discs come out as two single-disc
        // stacks (`LootTable.createStackSplitter`, `LootTable`). Assert the total.
        let items: BTreeSet<u16> = roll.iter().map(|(id, _)| *id).collect();
        assert_eq!(items.len(), 1, "one expanded item per roll: {roll:?}");
        let total: i32 = roll.iter().map(|(_, count)| count).sum();
        assert_eq!(total, 2, "entry modifier wraps the expanded item");
        discs.insert(roll[0].0);
    }
    assert!(discs.len() > 1, "rolls pick among the tag's members: {discs:?}");
}

/// `loot_table` with `expand: true` over a two-table holder set: each roll rolls exactly one
/// table, and both tables are reachable.
#[test]
fn expanded_nested_table_rolls_one_table_per_roll() {
    let table = json!({"pools": [{"rolls": 1, "entries": [{
        "type": "minecraft:loot_table",
        "expand": true,
        "value": [single_item_table("minecraft:stone"), single_item_table("minecraft:dirt")]
    }]}]});
    let mut seen = BTreeSet::new();
    for roll in rolls(&table, 0..40) {
        assert_eq!(roll.len(), 1, "expanded: one table per roll");
        seen.insert(roll[0].0);
    }
    let expected = BTreeSet::from([item_id("minecraft:stone"), item_id("minecraft:dirt")]);
    assert_eq!(seen, expected, "both tables are reachable");
}

/// The container's `modifier` applies to the nested table's stacks under `expand` too.
#[test]
fn expanded_nested_table_applies_the_entry_modifier() {
    let table = json!({"pools": [{"rolls": 1, "entries": [{
        "type": "minecraft:loot_table",
        "expand": true,
        "value": [single_item_table("minecraft:stone"), single_item_table("minecraft:dirt")],
        "modifier": [{"function": "minecraft:set_count", "count": 3}]
    }]}]});
    for roll in rolls(&table, 0..20) {
        assert_eq!(roll.len(), 1, "expanded: one table per roll");
        assert_eq!(roll[0].1, 3, "entry modifier wraps the nested table's items");
    }
}

/// Without `expand`, a holder-set list is one entry that rolls every table in it.
#[test]
fn unexpanded_table_list_rolls_every_table() {
    let table = json!({"pools": [{"rolls": 1, "entries": [{
        "type": "minecraft:loot_table",
        "value": [single_item_table("minecraft:stone"), single_item_table("minecraft:dirt")]
    }]}]});
    let expected = BTreeSet::from([item_id("minecraft:stone"), item_id("minecraft:dirt")]);
    for roll in rolls(&table, 0..5) {
        let items: BTreeSet<u16> = roll.iter().map(|(id, _)| *id).collect();
        assert_eq!(items, expected, "unexpanded: every table rolls");
    }
}

/// `LootPoolEntryContainer.adjustOutput` on composite entries (`LootPoolEntryContainer`):
/// a group's `modifier` wraps every leaf under it. Nested containers apply innermost first
/// (`LootPoolEntryContainer.expand` wraps the output each level down), so the group's `set_count 2`
/// runs after the alternatives' `set_count 5` and the outer value wins.
#[test]
fn composite_modifiers_apply_innermost_first_to_every_child_leaf() {
    let table = json!({"pools": [{"rolls": 1, "entries": [{
        "type": "minecraft:group",
        "modifier": [{"function": "minecraft:set_count", "count": 2}],
        "children": [{
            "type": "minecraft:alternatives",
            "modifier": [{"function": "minecraft:set_count", "count": 5}],
            "children": [{"type": "minecraft:item", "name": "minecraft:stone"}]
        }, {
            "type": "minecraft:item",
            "name": "minecraft:dirt"
        }]
    }]}]});
    let stone = item_id("minecraft:stone");
    let dirt = item_id("minecraft:dirt");
    for roll in rolls(&table, 0..40) {
        assert_eq!(roll.len(), 1, "one leaf per roll: {roll:?}");
        let (id, count) = roll[0];
        assert!(id == stone || id == dirt, "only the group's children: {roll:?}");
        assert_eq!(count, 2, "the outer group's modifier runs last: {roll:?}");
    }
}
