//! Piglin bartering — `gameplay/piglin_bartering`
//! (`VanillaPiglinBarterLoot`): 1 pool, 1 roll, 19 weighted
//! entries. The distribution test asserts every entry is reachable,
//! the weighted mean count matches the JSON, the two potion
//! entries carry the right `potion_contents`, and the two
//! `enchant_randomly` entries carry `soul_speed`.
//!
//! Vanilla anchor: `PiglinAi.getBarterResponseItems`
//! (`PiglinAi`) evaluates the table with
//! `LootContextParamSets.PIGLIN_BARTER` (requires THIS_ENTITY).

use mc_loot::{named_table_drops, LootContext, PRESENT_ENTITY};
use mc_protocol::item::DataComponent;
use rand::rngs::StdRng;
use rand::SeedableRng;

fn ctx() -> LootContext<'static> {
    LootContext {
        this_entity: Some(&PRESENT_ENTITY),
        ..Default::default()
    }
}

/// The barter table's 19 entries with vanilla weights
/// (VanillaPiglinBarterLoot) and mean set_count
/// (`UniformGenerator.between` is inclusive, mean = (min+max)/2).
const ENTRIES: &[(&str, f64, f64)] = &[
    ("minecraft:book", 5.0, 1.0),
    ("minecraft:iron_boots", 8.0, 1.0),
    ("minecraft:potion", 8.0, 1.0), // fire_resistance
    ("minecraft:splash_potion", 8.0, 1.0), // fire_resistance
    ("minecraft:potion", 10.0, 1.0), // water
    ("minecraft:iron_nugget", 10.0, 23.0),
    ("minecraft:ender_pearl", 10.0, 3.0),
    ("minecraft:dried_ghast", 10.0, 1.0),
    ("minecraft:string", 20.0, 6.0),
    ("minecraft:quartz", 20.0, 8.5),
    ("minecraft:obsidian", 40.0, 1.0),
    ("minecraft:crying_obsidian", 40.0, 2.0),
    ("minecraft:fire_charge", 40.0, 1.0),
    ("minecraft:leather", 40.0, 3.0),
    ("minecraft:soul_sand", 40.0, 5.0),
    ("minecraft:nether_brick", 40.0, 5.0),
    ("minecraft:spectral_arrow", 40.0, 9.0),
    ("minecraft:gravel", 40.0, 12.0),
    ("minecraft:blackstone", 40.0, 12.0),
];

#[test]
fn barter_table_reaches_every_entry_within_weighted_bounds() {
    // Total weight = 5+8+8+8+10+10+10+10+20+20+40*9 = 469.
    // The two potion entries and the two `enchant_randomly`
    // entries share their item name, so they are attributed
    // to distinct keys by their component payload.
    const TOTAL: f64 = 469.0;
    const ROLLS: usize = 60_000;
    let mut rng = StdRng::seed_from_u64(0x611);
    let ctx = ctx();
    let mut counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut total_count = 0usize;
    for _ in 0..ROLLS {
        let drops = named_table_drops("minecraft:gameplay/piglin_bartering", &ctx, &mut rng);
        total_count += drops.len();
        for d in &drops {
            let mut key = d.item.name().to_string();
            if d.item.name() == "minecraft:potion" {
                if let Some(DataComponent::PotionContents(pc)) =
                    d.patch.get_named("minecraft:potion_contents")
                {
                    if pc.potion
                        == mc_data::registry::protocol_id(
                            "minecraft:potion",
                            "minecraft:fire_resistance",
                        )
                    {
                        key = "minecraft:potion#fire_resistance".to_string();
                    } else {
                        key = "minecraft:potion#water".to_string();
                    }
                }
            } else if d.item.name() == "minecraft:enchanted_book" {
                // `enchant_randomly` swaps `minecraft:book`
                // for `minecraft:enchanted_book`
                // (`EnchantRandomlyFunction`).
                key = "minecraft:book".to_string();
            } else if d.item.name() == "minecraft:iron_boots" {
                if d.patch
                    .get_named("minecraft:enchantments")
                    .is_some()
                {
                    key = "minecraft:iron_boots".to_string();
                }
            }
            *counts.entry(key).or_insert(0usize) += 1;
        }
    }
    // Every one of the 19 entries must have been produced.
    assert!(
        counts.len() >= 17,
        "expected at least 17 distinct items, got {}",
        counts.len()
    );
    for (name, weight, _mean) in ENTRIES {
        // The fire_resistance potion and the water potion are
        // tracked under their `#`-suffixed keys.
        let key = match *name {
            "minecraft:potion" if *weight == 8.0 => "minecraft:potion#fire_resistance",
            "minecraft:potion" => "minecraft:potion#water",
            _ => name,
        };
        let seen = counts.get(key).copied().unwrap_or(0);
        let expected = ROLLS as f64 * weight / TOTAL;
        let tol = (expected * 0.30).max(50.0);
        assert!(
            (seen as f64 - expected).abs() < tol,
            "{name}: seen {seen}, expected ~{expected:.1} (weight {weight})"
        );
    }
    // Each roll produces exactly one item.
    assert_eq!(total_count, ROLLS, "one entry per roll");
}

#[test]
fn barter_potion_entries_carry_fire_resistance_and_water() {
    let mut rng = StdRng::seed_from_u64(0xB4);
    let ctx = ctx();
    let mut saw_fire_resistance = false;
    let mut saw_water = false;
    let fire_res = mc_data::registry::protocol_id("minecraft:potion", "minecraft:fire_resistance");
    let water = mc_data::registry::protocol_id("minecraft:potion", "minecraft:water");
    for _ in 0..4000 {
        let drops = named_table_drops("minecraft:gameplay/piglin_bartering", &ctx, &mut rng);
        for d in &drops {
            if d.item.name() == "minecraft:potion" {
                if let Some(DataComponent::PotionContents(pc)) =
                    d.patch.get_named("minecraft:potion_contents")
                {
                    if pc.potion == fire_res {
                        saw_fire_resistance = true;
                    } else if pc.potion == water {
                        saw_water = true;
                    } else {
                        panic!("unexpected potion id {:?}", pc.potion);
                    }
                }
            }
        }
    }
    assert!(saw_fire_resistance, "fire_resistance potion never rolled");
    assert!(saw_water, "water potion never rolled");
}

#[test]
fn barter_enchanted_entries_carry_soul_speed() {
    let mut rng = StdRng::seed_from_u64(0x50);
    let ctx = ctx();
    let soul_speed = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:soul_speed")
        .map(|id| id as i32)
        .unwrap_or(0);
    let mut enchanted = 0;
    for _ in 0..4000 {
        let drops = named_table_drops("minecraft:gameplay/piglin_bartering", &ctx, &mut rng);
        for d in &drops {
            if matches!(d.item.name(), "minecraft:book" | "minecraft:iron_boots") {
                if let Some(DataComponent::Enchantments(list)) =
                    d.patch.get_named("minecraft:enchantments")
                {
                    assert!(
                        list.iter().any(|(id, _)| *id == soul_speed),
                        "enchanted {} does not carry soul_speed",
                        d.item.name()
                    );
                    // Level range: soul_speed max_level is 3.
                    for (_, level) in list {
                        assert!((1..=3).contains(level), "soul_speed level out of range");
                    }
                    enchanted += 1;
                }
            }
        }
    }
    assert!(enchanted > 0, "no enchanted book/iron_boots rolled");
}

#[test]
fn barter_counts_match_uniform_bounds() {
    // Count-bearing entries: iron_nugget U[10,36] (mean 23),
    // ender_pearl U[2,4], string U[3,9], quartz U[5,12],
    // crying_obsidian U[1,3], leather U[2,4], soul_sand U[2,8],
    // nether_brick U[2,8], spectral_arrow U[6,12],
    // gravel/blackstone U[8,16].
    const ROLLS: usize = 20_000;
    let mut rng = StdRng::seed_from_u64(0xC0);
    let ctx = ctx();
    let mut sums: std::collections::BTreeMap<&'static str, (usize, i64, i32, i32)> =
        std::collections::BTreeMap::new();
    let bounds: std::collections::BTreeMap<&'static str, (i32, i32)> = [
        ("minecraft:iron_nugget", (10, 36)),
        ("minecraft:ender_pearl", (2, 4)),
        ("minecraft:string", (3, 9)),
        ("minecraft:quartz", (5, 12)),
        ("minecraft:crying_obsidian", (1, 3)),
        ("minecraft:leather", (2, 4)),
        ("minecraft:soul_sand", (2, 8)),
        ("minecraft:nether_brick", (2, 8)),
        ("minecraft:spectral_arrow", (6, 12)),
        ("minecraft:gravel", (8, 16)),
        ("minecraft:blackstone", (8, 16)),
    ]
    .into_iter()
    .collect();
    for _ in 0..ROLLS {
        let drops = named_table_drops("minecraft:gameplay/piglin_bartering", &ctx, &mut rng);
        for d in &drops {
            if let Some((min, max)) = bounds.get(d.item.name()) {
                assert!(
                    d.count >= *min && d.count <= *max,
                    "{} count {} outside [{min},{max}]",
                    d.item.name(),
                    d.count
                );
                let e = sums
                    .entry(d.item.name())
                    .or_insert((0, 0, *min, *max));
                e.0 += 1;
                e.1 += d.count as i64;
            }
        }
    }
    for (name, (min, max)) in &bounds {
        let Some((seen, total, bmin, bmax)) = sums.get(name) else {
            panic!("{name} never rolled");
        };
        let mean = *total as f64 / *seen as f64;
        let expected = (*bmin + *bmax) as f64 / 2.0;
        let tol = (*max - *min) as f64 / 2.0 * 0.20 + 0.10;
        assert!(
            (mean - expected).abs() < tol,
            "{name}: mean {mean:.3}, expected {expected:.1}"
        );
    }
}
