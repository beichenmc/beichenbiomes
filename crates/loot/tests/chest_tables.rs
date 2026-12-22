//! Chest loot-table coverage: every vanilla `data/minecraft/loot_table/chests/**`
//! table is embedded and parses, `LootTable.fill` distributes into the
//! container's empty slots, and the functions the chest corpus uses
//! (`set_name`, `exploration_map`, `set_instrument`, `set_enchantments`,
//! `enchant_with_levels`) write their components.

use mc_data::item::Item;
use mc_data::synced;
use mc_loot::{
    eval_table, fill_table, parse_table, ExplorationMap, ExplorerMaps, LootContext, LootRng,
    LootTables,
};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack as Stack};
use mc_protocol::text::Text;
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::json;

fn empty() -> Stack {
    Stack {
        item: Item::AIR,
        count: 0,
        patch: DataComponentPatch::default(),
    }
}

fn stack(name: &str, count: i32) -> Stack {
    Stack {
        item: Item::from_name(name).unwrap(),
        count,
        patch: DataComponentPatch::default(),
    }
}

/// `Vec<Stack>` is the container surface `fill_table` writes into.
fn filled(table: &str, seed: u64, size: usize) -> Vec<Stack> {
    let tables = LootTables::vanilla().expect("vanilla tables");
    let def = tables.for_chest(table).unwrap_or_else(|| panic!("{table} embedded"));
    let mut slots = vec![empty(); size];
    let mut rng = StdRng::seed_from_u64(seed);
    fill_table(def, &LootContext::default(), &mut rng, &mut slots);
    slots
}

/// Every `chests/**` file shipped under `assets/chests` resolves through
/// `LootTables::for_chest` (the registry parser rejects unknown functions).
#[test]
fn every_chest_table_is_embedded_and_parses() {
    let tables = LootTables::vanilla().expect("every embedded table parses");
    let names: Vec<&str> = tables
        .iter()
        .map(|(name, _)| name)
        .filter(|name| name.starts_with("minecraft:chests/"))
        .collect();
    assert_eq!(names.len(), 58, "all 58 vanilla chest tables are embedded (incl. abandoned camp)");
    for name in [
        "minecraft:chests/simple_dungeon",
        "minecraft:chests/desert_pyramid",
        "minecraft:chests/jungle_temple",
        "minecraft:chests/abandoned_mineshaft",
        "minecraft:chests/shipwreck_map",
        "minecraft:chests/end_city_treasure",
        "minecraft:chests/ancient_city",
        "minecraft:chests/ancient_city_ice_box",
        "minecraft:chests/pillager_outpost",
        "minecraft:chests/trial_chambers/reward_ominous_rare",
        "minecraft:chests/village/village_toolsmith",
    ] {
        assert!(tables.get(name).is_some(), "{name} present");
        assert!(tables.for_chest(name).is_some(), "for_chest({name})");
    }
    // Bare paths resolve too (`BuiltInLootTables.SIMPLE_DUNGEON` callers pass
    // the name without the `chests/` prefix through the same helper).
    assert!(tables.for_chest("simple_dungeon").is_some());
}

/// `minecraft:chests/ancient_city` (`assets/chests/ancient_city.json`): the
/// city chest's shape is two pools — `uniform 5..10` rolls over a 27-entry
/// main pool, and one roll of the trim pool (weight 75 `empty`, the
/// `ward_armor_trim_smithing_template`, the rarer
/// `silence_armor_trim_smithing_template`).
///
/// The entry set is read back from the parsed table rather than hand-copied,
/// so the assertion cannot drift from the embedded JSON: every produced stack
/// must be one of the table's own item entries (the second `book` entry's
/// `enchant_randomly` can yield any enchantable book, which is why the check
/// is on names present in the table plus the one transformed case).
#[test]
fn ancient_city_chest_matches_its_two_pool_shape() {
    use mc_loot::Entry;
    let tables = LootTables::vanilla().unwrap();
    let def = tables
        .for_chest("minecraft:chests/ancient_city")
        .expect("ancient_city chest table");
    // Pool 0: `uniform 5..10` rolls; pool 1: one roll with the trim weights.
    assert_eq!(def.pools.len(), 2, "two pools");
    let mut main: Vec<&str> = Vec::new();
    for e in &def.pools[0].entries {
        if let Entry::Item(s) = e {
            main.push(s.inner.as_str());
        }
    }
    assert_eq!(main.len(), 28, "the main pool's 28 item entries (26.4)");
    assert!(main.contains(&"minecraft:sculk_catalyst"), "city-specific entry");
    assert!(main.contains(&"minecraft:echo_shard"), "city-specific entry");
    assert!(main.contains(&"minecraft:disc_fragment_5"), "city-specific entry");
    let mut trims: Vec<&str> = Vec::new();
    for e in &def.pools[1].entries {
        if let Entry::Item(s) = e {
            trims.push(s.inner.as_str());
        }
    }
    assert_eq!(trims.len(), 2, "the two trim templates");
    assert!(trims.contains(&"minecraft:silence_armor_trim_smithing_template"));

    // A filled chest draws from those names (the `enchant_randomly` book can
    // come back as an `enchanted_book`, the one transformed case) and never
    // over-fills a slot.
    let mut total_occupied = 0;
    for seed in 0..8u64 {
        let slots = filled("minecraft:chests/ancient_city", seed, 27);
        let occupied: Vec<&Stack> = slots.iter().filter(|s| !s.is_empty()).collect();
        assert!(!occupied.is_empty(), "seed {seed}: a city chest is not empty");
        for s in &occupied {
            let name = s.item.name();
            assert!(
                main.contains(&name)
                    || trims.contains(&name)
                    || name == "minecraft:enchanted_book",
                "seed {seed}: {name} is not an ancient_city entry"
            );
            assert!(s.count >= 1 && s.count <= 64, "seed {seed}: sane stack count");
        }
        total_occupied += occupied.len();
    }
    // The `uniform 5..10` roll floor shows over 8 seeds.
    assert!(
        total_occupied >= 8 * 5,
        "the uniform 5..10 roll produces at least five stacks per chest \
         (got {total_occupied} over 8 seeds)"
    );
}

/// `LootTable.fill`: a dungeon chest has loot, no slot exceeds the stack
/// cap, and every produced stack sits in a previously empty slot.
#[test]
fn dungeon_chest_fills_empty_slots() {
    let slots = filled("minecraft:chests/simple_dungeon", 42, 27);
    let occupied: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.is_empty())
        .map(|(i, _)| i)
        .collect();
    assert!(!occupied.is_empty(), "a dungeon chest contains items");
    for slot in &occupied {
        let s = &slots[*slot];
        assert!(s.count >= 1, "no zero-count stack lands in a slot");
        assert!(s.count <= 64, "counts are split to max stack size");
    }
}

/// `getAvailableSlots` only reports empty slots: pre-filled slots keep their
/// stack. `shuffleAndSplitItems` never over-fills: a one-slot container gets
/// at most one stack.
#[test]
fn fill_respects_existing_contents_and_container_size() {
    let mut slots = vec![empty(); 2];
    slots[1] = stack("minecraft:stone", 5);
    let tables = LootTables::vanilla().unwrap();
    let def = tables.for_chest("minecraft:chests/simple_dungeon").unwrap();
    let mut rng = StdRng::seed_from_u64(7);
    fill_table(def, &LootContext::default(), &mut rng, &mut slots);
    assert_eq!(slots[1].item.name(), "minecraft:stone", "filled slot untouched");
    assert_eq!(slots[1].count, 5);

    let mut tiny = vec![empty(); 1];
    let mut rng = StdRng::seed_from_u64(7);
    fill_table(def, &LootContext::default(), &mut rng, &mut tiny);
    // The rolled stack(s) beyond the single slot are dropped (vanilla logs
    // "Tried to over-fill a container" and stops).
    let filled_slots = tiny.iter().filter(|s| !s.is_empty()).count();
    assert!(filled_slots <= 1);
}

/// Same seed + same table ⇒ identical placement (the seed is the whole state).
#[test]
fn fill_is_deterministic_for_a_seed() {
    let a = filled("minecraft:chests/desert_pyramid", 20261017, 27);
    let b = filled("minecraft:chests/desert_pyramid", 20261017, 27);
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x.item, y.item);
        assert_eq!(x.count, y.count);
    }
    assert!(a.iter().any(|s| !s.is_empty()));
}

/// `set_name` with `target: item_name` writes the text component.
#[test]
fn set_name_writes_item_name() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:paper",
                "functions": [{
                    "function": "minecraft:set_name",
                    "name": {"translate": "filled_map.buried_treasure"},
                    "target": "item_name"
                }]
            }]
        }]
    }))
    .unwrap();
    let mut rng = StdRng::seed_from_u64(1);
    let out = eval_table(&table, &LootContext::default(), &mut rng);
    assert_eq!(out.len(), 1);
    match out[0].patch.get_named("item_name") {
        Some(DataComponent::Component(text)) => {
            assert_eq!(**text, Text::translatable("filled_map.buried_treasure"));
        }
        other => panic!("item_name component written, got {other:?}"),
    }
    assert!(out[0].patch.get_named("custom_name").is_none());
}

fn id(registry: &str, name: &str) -> i32 {
    synced::entry_id(registry, name).unwrap_or_else(|| panic!("{name} in {registry}")) as i32
}

/// `set_enchantments` turns a book into an enchanted book and stores the
/// level in `stored_enchantments` (trial chamber reward table's wind_burst).
#[test]
fn set_enchantments_writes_stored_enchantments() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:book",
                "functions": [{
                    "function": "minecraft:set_enchantments",
                    "enchantments": {"minecraft:wind_burst": 1.0}
                }]
            }]
        }]
    }))
    .unwrap();
    let mut rng = StdRng::seed_from_u64(3);
    let out = eval_table(&table, &LootContext::default(), &mut rng);
    assert_eq!(out[0].item.name(), "minecraft:enchanted_book");
    match out[0].patch.get_named("stored_enchantments") {
        Some(DataComponent::Enchantments(list)) => {
            assert_eq!(
                list,
                &vec![(id("minecraft:enchantment", "minecraft:wind_burst"), 1)]
            );
        }
        other => panic!("stored_enchantments written, got {other:?}"),
    }
}

/// `set_enchantments` with `add: true` adds to the level already written: the second entry is
/// `clamp(getLevel + provider, 0, 255)` (`SetEnchantmentsFunction`), so 200 + 100
/// saturates at 255 (a replace would write 100, an unclamped add 300).
#[test]
fn set_enchantments_add_saturates_at_255() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:book",
                "functions": [
                    {
                        "function": "minecraft:set_enchantments",
                        "enchantments": {"minecraft:wind_burst": 200.0}
                    },
                    {
                        "function": "minecraft:set_enchantments",
                        "add": true,
                        "enchantments": {"minecraft:wind_burst": 100.0}
                    }
                ]
            }]
        }]
    }))
    .unwrap();
    let mut rng = StdRng::seed_from_u64(3);
    let out = eval_table(&table, &LootContext::default(), &mut rng);
    match out[0].patch.get_named("stored_enchantments") {
        Some(DataComponent::Enchantments(list)) => {
            assert_eq!(
                list,
                &vec![(id("minecraft:enchantment", "minecraft:wind_burst"), 255)]
            );
        }
        other => panic!("stored_enchantments written, got {other:?}"),
    }
}

/// `set_instrument` draws one member of `#minecraft:regular_goat_horns` and
/// writes the `instrument` holder id. Ponder is the goat horn's default
/// instrument (`Items`), so drawing it leaves no patch entry
/// (`PatchedDataComponentMap`).
#[test]
fn set_instrument_picks_a_regular_goat_horn() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:goat_horn",
                "functions": [{
                    "function": "minecraft:set_instrument",
                    "options": "#minecraft:regular_goat_horns"
                }]
            }]
        }]
    }))
    .unwrap();
    let allowed = [
        "minecraft:ponder_goat_horn",
        "minecraft:sing_goat_horn",
        "minecraft:seek_goat_horn",
        "minecraft:feel_goat_horn",
    ];
    let (mut written, mut default) = (0, 0);
    for seed in 0..16 {
        let mut rng = StdRng::seed_from_u64(seed);
        let out = eval_table(&table, &LootContext::default(), &mut rng);
        match out[0].patch.get_named("instrument") {
            Some(DataComponent::Instrument(instrument)) => {
                let name = synced::ALL
                    .iter()
                    .find(|r| r.name == "minecraft:instrument")
                    .unwrap()
                    .entries[*instrument as usize];
                assert!(
                    allowed.contains(&name) && name != "minecraft:ponder_goat_horn",
                    "seed {seed}: {name} is a regular, non-default goat horn"
                );
                written += 1;
            }
            None => default += 1,
            other => panic!("instrument component written as {other:?}"),
        }
    }
    assert!(written > 0 && default > 0, "written {written}, default {default}");
}

/// A test explorer: answers every search with a filled map of a fixed spot.
struct FixedExplorer;

impl ExplorerMaps for FixedExplorer {
    fn explorer_map(&mut self, _spec: &ExplorationMap, item: mc_data::item::Item) -> Option<Stack> {
        // 26.3 writes `MAP_ID` onto the stack it is given (`MapItem`,
        // `ExplorationMapFunction`), so the item id is the entry's own.
        let mut s = stack(item.name(), 1);
        s.patch.set_named("map_id", DataComponent::MapId(7));
        Some(s)
    }
}

/// `exploration_map` replaces a map when the world half finds a structure,
/// and leaves the stack alone without one.
#[test]
fn exploration_map_replaces_a_map() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:filled_map",
                "functions": [{
                    "function": "minecraft:exploration_map",
                    "decoration": "minecraft:red_x",
                    "zoom": 1,
                    "skip_existing_chunks": false
                }]
            }]
        }]
    }))
    .unwrap();
    let explorer = std::cell::RefCell::new(FixedExplorer);
    let make = |spec: &ExplorationMap, item| explorer.borrow_mut().explorer_map(spec, item);
    let ctx = LootContext {
        exploration_map: Some(&make),
        ..Default::default()
    };
    let mut rng = StdRng::seed_from_u64(0);
    let out = eval_table(&table, &ctx, &mut rng);
    assert_eq!(out[0].item.name(), "minecraft:filled_map");
    assert!(matches!(
        out[0].patch.get_named("map_id"),
        Some(DataComponent::MapId(7))
    ));

    // No world half (`ORIGIN` absent): the map is returned unchanged.
    let mut rng = StdRng::seed_from_u64(0);
    let out = eval_table(&table, &LootContext::default(), &mut rng);
    assert_eq!(out[0].item.name(), "minecraft:filled_map");
}

/// `enchant_with_levels` enchants a book (end-city treasure): the item
/// becomes an enchanted book with at least one stored enchantment.
#[test]
fn enchant_with_levels_enchants_books() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:book",
                "functions": [{
                    "function": "minecraft:enchant_with_levels",
                    "levels": {"type": "minecraft:uniform", "min": 20.0, "max": 39.0},
                    "options": "#minecraft:on_random_loot"
                }]
            }]
        }]
    }))
    .unwrap();
    let mut saw_enchanted = false;
    for seed in 0..32 {
        let mut rng = StdRng::seed_from_u64(seed);
        let out = eval_table(&table, &LootContext::default(), &mut rng);
        if out[0].item.name() == "minecraft:enchanted_book" {
            match out[0].patch.get_named("stored_enchantments") {
                Some(DataComponent::Enchantments(list)) => assert!(!list.is_empty()),
                other => panic!("stored_enchantments written, got {other:?}"),
            }
            saw_enchanted = true;
        }
    }
    assert!(saw_enchanted, "level 20-39 always enchants a book");
}

/// `enchant_with_levels` on a non-enchantable item is a no-op that draws
/// nothing (no `minecraft:enchantable` component → `selectEnchantment`
/// returns before the first draw).
#[test]
fn enchant_with_levels_skips_non_enchantable_items() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:golden_apple",
                "functions": [{
                    "function": "minecraft:enchant_with_levels",
                    "levels": 30.0
                }]
            }]
        }]
    }))
    .unwrap();
    let mut rng = StdRng::seed_from_u64(5);
    let out = eval_table(&table, &LootContext::default(), &mut rng);
    assert_eq!(out[0].item.name(), "minecraft:golden_apple");
    assert!(out[0].patch.get_named("enchantments").is_none());
}

/// `fill_table` draws from the RNG the caller seeded; two different seeds
/// diverge over enough tables (sanity check that the seed is used at all).
#[test]
fn different_seeds_produce_different_chests() {
    let a = filled("minecraft:chests/woodland_mansion", 1, 27);
    let b = filled("minecraft:chests/woodland_mansion", 2, 27);
    assert_ne!(
        a.iter().map(|s| (s.item, s.count)).collect::<Vec<_>>(),
        b.iter().map(|s| (s.item, s.count)).collect::<Vec<_>>()
    );
}

/// A `RandomSource`-shaped driver: `next_bool` must reach the server's
/// vanilla port (`RandomSource.nextBoolean`), so the trait carries it.
#[test]
fn loot_rng_exposes_next_bool() {
    let mut rng = StdRng::seed_from_u64(9);
    let mut trues = 0;
    for _ in 0..100 {
        if rng.next_bool() {
            trues += 1;
        }
    }
    assert!(trues > 20 && trues < 80);
}

/// `fill_table_with_enchantments` rolls with the caller's enchantment registry and the
/// context's item-modifier registry, which is what the container paths
/// (`chest_loot::fill_pending`, `unpack_for_drop`) now pass: a `reference` in the table
/// resolves, and the fill still distributes through vanilla's slot order.
#[test]
fn fill_table_resolves_context_modifiers_and_keeps_the_distribution() {
    struct Mods(std::collections::HashMap<String, mc_loot::LootFunction>);
    impl mc_loot::ItemModifierLookup for Mods {
        fn item_modifier(&self, name: &str) -> Option<&mc_loot::LootFunction> {
            self.0.get(name)
        }
    }

    let modifier = mc_loot::parse_item_modifier(&json!({
        "function": "minecraft:set_count",
        "count": 7
    }))
    .expect("parse modifier");
    let mut map = std::collections::HashMap::new();
    map.insert("test:seven".to_string(), modifier);
    let mods = Mods(map);

    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:stone",
                "functions": [{"function": "minecraft:reference", "name": "test:seven"}]
            }]
        }]
    }))
    .expect("parse table");

    let ctx = LootContext { item_modifiers: Some(&mods), ..Default::default() };
    let mut slots = vec![empty(); 4];
    let mut rng = StdRng::seed_from_u64(11);
    mc_loot::fill_table_with_enchantments(&table, &ctx, mc_rules::enchant::registry(), &mut rng, &mut slots);

    // `LootTable.shuffleAndSplitItems` splits an oversized stack over the free slots, so the
    // evidence is the total, not the slot count.
    let total: i32 = slots.iter().filter(|s| !s.is_empty()).map(|s| s.count).sum();
    assert_eq!(total, 7, "the referenced modifier ran in the container roll: {slots:?}");
}

/// Without the registry in the context `reference` keeps the stack, so the test above is
/// really exercising the wiring rather than a constant.
#[test]
fn fill_table_without_the_registry_leaves_a_reference_alone() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:stone",
                "functions": [{"function": "minecraft:reference", "name": "test:seven"}]
            }]
        }]
    }))
    .expect("parse table");
    let mut slots = vec![empty(); 4];
    let mut rng = StdRng::seed_from_u64(11);
    mc_loot::fill_table_with_enchantments(
        &table,
        &LootContext::default(),
        mc_rules::enchant::registry(),
        &mut rng,
        &mut slots,
    );
    let total: i32 = slots.iter().filter(|s| !s.is_empty()).map(|s| s.count).sum();
    assert_eq!(total, 1, "no registry leaves the count at the entry's 1");
}

/// The trial-chamber non-chest containers: `dispensers/trial_chambers/*` and
/// `pots/trial_chambers/corridor` are `RandomizableContainer` tables the
/// trial-chamber templates name by id. Without them embedded, a placed
/// dispenser or decorated pot carried a `LootTable` that could never resolve
/// (`chest_loot`'s `tables.get(&table)` warns "table not embedded" and the
/// container unpacks empty).
#[test]
fn trial_chamber_dispenser_and_pot_tables_are_embedded() {
    let tables = LootTables::vanilla().expect("vanilla tables");
    for name in [
        "minecraft:dispensers/trial_chambers/chamber",
        "minecraft:dispensers/trial_chambers/corridor",
        "minecraft:dispensers/trial_chambers/water",
        "minecraft:pots/trial_chambers/corridor",
    ] {
        let def = tables
            .get(name)
            .unwrap_or_else(|| panic!("{name} is embedded"));
        assert!(!def.pools.is_empty(), "{name} has pools");
    }
}
