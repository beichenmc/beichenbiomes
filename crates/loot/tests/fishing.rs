//! `minecraft:gameplay/fishing` loot table resolution + the
//! `FishingHookPredicate` (`FishingHookPredicate`) open-water
//! gate on the treasure pool.
//!
//! Weight math (`EntryBase.getWeight = max(floor(weight + quality*luck), 0)`)
//! makes the pool choice deterministic at high luck:
//! - `luck = 50, open_water = false`: junk (10-100) clamps to 0, treasure
//!   (5+100) is excluded by its `entity_properties` condition, fish (85-50)
//!   is the only pick.
//! - `luck = 200, open_water = true`: junk/fish clamp to 0, treasure (405)
//!   is the only pick.

use mc_loot::{eval_table_with_tables, EntityInfo, LootContext, LootTables};
use rand::SeedableRng;

fn roll(open_water: bool, luck: f32) -> Vec<String> {
    let tables = LootTables::vanilla().expect("vanilla loot tables parse");
    let table = tables
        .get("minecraft:gameplay/fishing")
        .expect("minecraft:gameplay/fishing is embedded");
    let info = EntityInfo {
        type_name: Some("minecraft:fishing_bobber"),
        fishing_open_water: Some(open_water),
        pos: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&info),
        origin: Some([0.0, 64.0, 0.0]),
        luck,
        ..Default::default()
    };
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    eval_table_with_tables(table, &ctx, Some(tables), &mut rng)
        .iter()
        .map(|s| s.item.name().to_string())
        .collect()
}

#[test]
fn everything_parses_and_the_fishing_table_is_embedded() {
    let tables = LootTables::vanilla().expect("all embedded tables parse");
    assert!(tables.get("minecraft:gameplay/fishing").is_some());
    assert!(tables.get("minecraft:gameplay/fishing/fish").is_some());
    assert!(tables.get("minecraft:gameplay/fishing/junk").is_some());
    assert!(tables.get("minecraft:gameplay/fishing/treasure").is_some());
}

#[test]
fn not_open_water_rolls_the_fish_subtable_only() {
    let items = roll(false, 50.0);
    assert_eq!(items.len(), 1, "one roll: {items:?}");
    assert!(
        ["minecraft:cod", "minecraft:salmon", "minecraft:tropical_fish", "minecraft:pufferfish"]
            .contains(&items[0].as_str()),
        "expected a fish-subtable item, got {}",
        items[0]
    );
}

#[test]
fn open_water_unlocks_the_treasure_pool() {
    let items = roll(true, 200.0);
    assert_eq!(items.len(), 1, "one roll: {items:?}");
    assert!(
        ["minecraft:name_tag", "minecraft:saddle", "minecraft:bow", "minecraft:fishing_rod",
         "minecraft:book", "minecraft:nautilus_shell"]
            .contains(&items[0].as_str()),
        "expected a treasure-subtable item, got {}",
        items[0]
    );
}
