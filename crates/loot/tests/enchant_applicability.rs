//! Enchantment applicability across every enchanting source (rows 25 and 33 of
//! `docs/playtest-2026-11-14.md`): an enchantment may only land on an item its
//! `supported_items` accepts, and the table only offers `primary_items`.
//!
//! Vanilla anchors:
//! - `Enchantment.isSupportedItem`/`canEnchant` (185-187`)
//! - `Enchantment.isPrimaryItem`
//! - `EnchantmentHelper.getAvailableEnchantmentResults`
//! - `EnchantRandomlyFunction.run`
//! - `EnchantWithLevelsFunction.run`
//!
//! The vanilla item tags the predicates resolve against are the embedded
//! `tags.json` corpus (`minecraft:item` / `minecraft:enchantable/*`), which the
//! extractor takes from the pinned 26.3 pack, so no hand-written class table
//! sits between the data and the predicates any more.

use mc_data::item::Item;
use mc_data::synced;
use mc_loot::{trade_registry, LootContext, LootTables};
use mc_protocol::item::{DataComponent, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;

/// Registry name of a synced `minecraft:enchantment` id.
fn enchantment_name(id: i32) -> Option<&'static str> {
    let reg = synced::ALL.iter().find(|r| r.name == "minecraft:enchantment")?;
    reg.entries.get(id as usize).copied()
}

/// The enchantments a stack carries, by registry name (`enchantments`, or
/// `stored_enchantments` once a book was transmuted).
fn stack_enchantments(stack: &ItemStack) -> Vec<(&'static str, i32)> {
    let key = if stack.item.name() == "minecraft:enchanted_book" {
        "stored_enchantments"
    } else {
        "enchantments"
    };
    match stack.patch.get_named(key) {
        Some(DataComponent::Enchantments(list)) => list
            .iter()
            .filter_map(|(id, level)| enchantment_name(*id).map(|name| (name, *level)))
            .collect(),
        _ => Vec::new(),
    }
}

/// `Enchantment.canEnchant` for a stack: every enchantment it carries is in
/// that enchantment's `supported_items`. Books are exempt (vanilla skips the
/// compatibility filter for a plain book target: the stored enchantments are
/// what gets written, and a book supports everything).
fn assert_supported(reg: &mc_rules::enchant::Enchantments, stack: &ItemStack, context: &str) {
    if stack.item.name() == "minecraft:book" || stack.item.name() == "minecraft:enchanted_book" {
        return;
    }
    for (name, level) in stack_enchantments(stack) {
        let def = reg.get(name).unwrap_or_else(|| panic!("{context}: {name} is a registry entry"));
        assert!(
            def.is_supported_item(stack.item),
            "{context}: {} carries {name} {level}, but `supported_items` ({:?}) does not accept \
             {} — Enchantment.canEnchant",
            stack.item.name(),
            def.supported_items,
            stack.item.name()
        );
    }
}

/// The two predicates on the pairs the bug sheet names, plus the enchantment
/// classes the tags separate (melee vs spear, armor slots, durability).
/// Expected values are the vanilla tag contents, not our reading of them:
/// e.g. `#minecraft:enchantable/lunge` lists the seven spears and
/// `#minecraft:enchantable/sharp_weapon` adds the swords and axes.
#[test]
fn applicability_predicates_match_the_vanilla_tags() {
    use mc_data::item::Item as I;
    let reg = mc_rules::enchant::registry();
    let item = |name: &str| I::from_name(name).unwrap_or_else(|| panic!("{name}"));

    // `(enchantment, item, supported, primary)`
    let cases: &[(&str, &str, bool, bool)] = &[
        // The bastion-sword bug (row 33): lunge is a spear-only enchantment.
        ("minecraft:lunge", "minecraft:diamond_sword", false, false),
        ("minecraft:lunge", "minecraft:wooden_spear", true, true),
        ("minecraft:lunge", "minecraft:golden_boots", false, false),
        // Sharpness (row 25's golden boots): supported on swords/axes/spears,
        // primary only on melee weapons (swords, axes) — NOT boots.
        ("minecraft:sharpness", "minecraft:diamond_sword", true, true),
        ("minecraft:sharpness", "minecraft:golden_boots", false, false),
        ("minecraft:sharpness", "minecraft:wooden_spear", true, true),
        // Protection has no `primary_items`: every supported item is primary.
        ("minecraft:protection", "minecraft:diamond_chestplate", true, true),
        ("minecraft:protection", "minecraft:diamond_sword", false, false),
        ("minecraft:protection", "minecraft:elytra", false, false),
        // Boot-only enchantments.
        ("minecraft:depth_strider", "minecraft:golden_boots", true, true),
        ("minecraft:depth_strider", "minecraft:diamond_chestplate", false, false),
        // Breakable-only.
        ("minecraft:mending", "minecraft:diamond_pickaxe", true, true),
        ("minecraft:mending", "minecraft:carrot", false, false),
        // Weapon classes stay apart.
        ("minecraft:loyalty", "minecraft:trident", true, true),
        ("minecraft:loyalty", "minecraft:diamond_sword", false, false),
        ("minecraft:power", "minecraft:bow", true, true),
        ("minecraft:power", "minecraft:crossbow", false, false),
        ("minecraft:quick_charge", "minecraft:crossbow", true, true),
        ("minecraft:quick_charge", "minecraft:bow", false, false),
        ("minecraft:wind_burst", "minecraft:mace", true, true),
        ("minecraft:wind_burst", "minecraft:diamond_sword", false, false),
        // Respiration's `supported_items` is `#minecraft:enchantable/head_armor`:
        // every helmet, and nothing below the neck.
        ("minecraft:respiration", "minecraft:turtle_helmet", true, true),
        ("minecraft:respiration", "minecraft:diamond_helmet", true, true),
        ("minecraft:respiration", "minecraft:diamond_chestplate", false, false),
    ];
    for &(name, item_name, supported, primary) in cases {
        let def = reg.get(name).unwrap_or_else(|| panic!("{name} in the registry"));
        assert_eq!(
            def.is_supported_item(item(item_name)),
            supported,
            "Enchantment.canEnchant({name}, {item_name}) — supported_items {:?}",
            def.supported_items
        );
        assert_eq!(
            def.is_primary_item(item(item_name)),
            primary,
            "Enchantment.isPrimaryItem({name}, {item_name}) — primary_items {:?}",
            def.primary_items
        );
    }
}

/// Every vanilla enchantment's predicates run against the real item tags: an
/// unknown tag accepts nothing (`HolderSet.contains` on an empty set), and the
/// `#tag`/plain-id forms both resolve.
#[test]
fn unknown_tags_accept_nothing_and_plain_ids_resolve() {
    let sword = Item::from_name("minecraft:diamond_sword").unwrap();
    assert!(!mc_rules::enchant::reference_accepts_item("#minecraft:not_a_tag", sword));
    assert!(mc_rules::enchant::reference_accepts_item("minecraft:diamond_sword", sword));
    assert!(mc_rules::enchant::reference_accepts_item("diamond_sword", sword));
    assert!(!mc_rules::enchant::reference_accepts_item("minecraft:iron_sword", sword));
    // The loot crate's alias keeps the same answer (the UHC plugin calls it).
    assert!(!mc_loot::set_reference_accepts("#minecraft:not_a_tag", sword));
    assert!(mc_loot::set_reference_accepts("#minecraft:enchantable/melee_weapon", sword));
}

/// The chest-loot class (row 33): every enchantment written by any chest
/// table's `enchant_randomly`/`enchant_with_levels` fits its item. The bastion
/// tables are the reported ones; the sweep covers all 58 chest tables so the
/// next table that enchants is covered too.
#[test]
fn chest_loot_never_enchants_an_item_it_does_not_support() {
    let reg = mc_rules::enchant::registry();
    let tables = LootTables::vanilla().expect("vanilla tables");
    let mut stems = 0;
    let mut enchanted_stacks = 0;
    for (name, def) in tables.iter() {
        if !name.starts_with("minecraft:chests/") {
            continue;
        }
        stems += 1;
        for seed in 0..24u64 {
            let mut rng = StdRng::seed_from_u64(seed.wrapping_mul(31) ^ stems);
            let mut slots = vec![
                ItemStack { item: Item::AIR, count: 0, patch: Default::default() };
                27
            ];
            mc_loot::fill_table(def, &LootContext::default(), &mut rng, &mut slots);
            for stack in &slots {
                if stack.is_empty() {
                    continue;
                }
                let enchs = stack_enchantments(stack);
                if !enchs.is_empty() {
                    enchanted_stacks += 1;
                }
                assert_supported(reg, stack, name);
            }
        }
    }
    assert_eq!(stems, 58, "all 58 vanilla chest tables");
    assert!(enchanted_stacks > 0, "the sweep actually produced enchanted loot");
}

/// The villager-trade class: `enchant_with_levels`/`enchant_randomly` in the
/// trade corpus (weaponsmith iron sword, librarian books) only produce
/// supported pairs. Books stay exempt, as vanilla skips the check for them.
#[test]
fn trades_never_enchants_an_item_it_does_not_support() {
    let reg = mc_rules::enchant::registry();
    let registry = trade_registry().expect("trade registry parses");
    let mut offers = 0;
    for profession in [
        "armorer", "butcher", "cartographer", "cleric", "farmer", "fisherman",
        "fletcher", "leatherworker", "librarian", "mason", "shepherd", "toolsmith",
        "weaponsmith",
    ] {
        for level in 1..=5 {
            for seed in 0..12u64 {
                let name = format!("minecraft:{profession}/level_{level}");
                let mut rng = StdRng::seed_from_u64(seed);
                let offered = registry.offers(&name, None, &mut rng, &mut mc_loot::NoOrigin);
                for offer in offered.iter() {
                    offers += 1;
                    assert_supported(reg, &offer.result, &name);
                }
            }
        }
    }
    assert!(offers > 0, "offers were generated");
}
