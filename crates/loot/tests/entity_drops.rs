//! Behavioural tests for `entity_drops` (+ `base_experience_reward`) against
//! vanilla entity loot tables.
//!
//! Expected means are computed from the runtime-extracted vanilla loot tables
//! (`vanilla-data/`, loaded via `BEICHEN_DATA_DIR`), not from the implementation:
//! uniform `set_count` bounds are
//! inclusive (`Mth.nextInt`), `enchanted_count_increase` adds
//! `round(level * U[0,1))`, and `random_chance_with_enchanted_bonus` uses the
//! unenchanted chance at level 0 and the `LevelBasedValue` above it.

use mc_data::item::Item;
use mc_data::synced;
use mc_loot::{base_experience_reward, entity_drops, EntityInfo, LootContext};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;
use rand::Rng;
use serde_json::json;

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).unwrap(),
        count,
        patch: DataComponentPatch::default(),
    }
}

/// Item with `minecraft:enchantments` = `[(enchantment id, level)]`
/// (`Enchantment.STREAM_CODEC` writes plain synced-registry ids).
fn enchanted(name: &str, enchs: &[(&str, i32)]) -> ItemStack {
    let mut s = stack(name, 1);
    let list: Vec<(i32, i32)> = enchs
        .iter()
        .map(|(n, l)| {
            (
                synced::entry_id("minecraft:enchantment", &format!("minecraft:{n}")).unwrap() as i32,
                *l,
            )
        })
        .collect();
    s.patch
        .set_named("minecraft:enchantments", DataComponent::Enchantments(list));
    s
}

/// Sum of dropped counts of `item` across a whole drop list.
fn count_of(drops: &[ItemStack], item: &str) -> i64 {
    drops
        .iter()
        .filter(|s| s.item.name() == item)
        .map(|s| s.count as i64)
        .sum()
}

fn has(drops: &[ItemStack], item: &str) -> bool {
    drops.iter().any(|s| s.item.name() == item)
}

/// `EnchantmentHelper.getEnchantmentLevel(ench, entity)` for one enchantment.
fn only(name: &'static str, level: i32) -> impl Fn(&str) -> i32 {
    move |want: &str| if want == name { level } else { 0 }
}

const SAMPLES: usize = 20_000;

#[test]
fn zombie_rotten_flesh_mean_matches_json() {
    let mut rng = StdRng::seed_from_u64(101);
    let this = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        ..Default::default()
    };

    // No looting: pool0 `set_count` uniform 0..2 (inclusive) → mean 1.0.
    let ctx = LootContext {
        this_entity: Some(&this),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut total = 0i64;
    for _ in 0..SAMPLES {
        total += count_of(&entity_drops("minecraft:zombie", &ctx, &mut rng), "minecraft:rotten_flesh");
    }
    let mean = total as f64 / SAMPLES as f64;
    assert!((mean - 1.0).abs() < 0.03, "zombie rotten flesh mean {mean} (expected ~1.0)");

    // Looting III: `enchanted_count_increase` adds round(3 * U[0,1)) with
    // E = 1.5 (0 w.p. 1/6, 1 w.p. 1/3, 2 w.p. 1/3, 3 w.p. 1/6) → 1.0 + 1.5.
    let looting = only("minecraft:looting", 3);
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&player),
        attacking_player: Some(&player),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut total = 0i64;
    for _ in 0..SAMPLES {
        total += count_of(&entity_drops("minecraft:zombie", &ctx, &mut rng), "minecraft:rotten_flesh");
    }
    let mean = total as f64 / SAMPLES as f64;
    assert!((mean - 2.5).abs() < 0.05, "zombie rotten flesh looting III mean {mean} (expected ~2.5)");
}

#[test]
fn skeleton_bones_and_arrows() {
    let mut rng = StdRng::seed_from_u64(102);
    let this = EntityInfo {
        type_name: Some("minecraft:skeleton"),
        is_living: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut bones = 0i64;
    let mut arrows = 0i64;
    for _ in 0..SAMPLES {
        let drops = entity_drops("minecraft:skeleton", &ctx, &mut rng);
        // Each pool rolls `uniform 0..2`; a 0-count stack is dropped as empty.
        assert!(drops.len() <= 2, "skeleton drops at most one stack per pool: {drops:?}");
        for d in &drops {
            assert!(
                matches!(d.item.name(), "minecraft:bone" | "minecraft:arrow"),
                "unexpected skeleton drop {d:?}"
            );
            assert!((1..=2).contains(&d.count), "skeleton count {}", d.count);
        }
        bones += count_of(&drops, "minecraft:bone");
        arrows += count_of(&drops, "minecraft:arrow");
    }
    let (b, a) = (
        bones as f64 / SAMPLES as f64,
        arrows as f64 / SAMPLES as f64,
    );
    // Both pools: uniform 0..2 → mean 1.0 (0-count stacks drop nothing).
    assert!((b - 1.0).abs() < 0.03, "bone mean {b}");
    assert!((a - 1.0).abs() < 0.03, "arrow mean {a}");

    // Looting III → +1.5 each.
    let looting = only("minecraft:looting", 3);
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&player),
        attacking_player: Some(&player),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut bones = 0i64;
    let mut arrows = 0i64;
    for _ in 0..SAMPLES {
        let drops = entity_drops("minecraft:skeleton", &ctx, &mut rng);
        bones += count_of(&drops, "minecraft:bone");
        arrows += count_of(&drops, "minecraft:arrow");
    }
    let (b, a) = (
        bones as f64 / SAMPLES as f64,
        arrows as f64 / SAMPLES as f64,
    );
    assert!((b - 2.5).abs() < 0.05, "bone looting III mean {b}");
    assert!((a - 2.5).abs() < 0.05, "arrow looting III mean {a}");
}

#[test]
fn blaze_rod_only_when_killed_by_player() {
    let mut rng = StdRng::seed_from_u64(103);
    let this = EntityInfo {
        type_name: Some("minecraft:blaze"),
        is_living: true,
        ..Default::default()
    };
    // Killer without LAST_DAMAGE_PLAYER (e.g. another mob): the pool's
    // `killed_by_player` gate fails → never a blaze rod.
    let looting = only("minecraft:looting", 3);
    let mob = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        enchantment_level: Some(&looting),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&mob),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    for _ in 0..2_000 {
        assert!(
            !has(&entity_drops("minecraft:blaze", &ctx, &mut rng), "minecraft:blaze_rod"),
            "blaze rod must require a player kill"
        );
    }

    // Player kill, looting III: `set_count` uniform 0..1 (mean 0.5) plus
    // `enchanted_count_increase` mean 1.5 → 2.0.
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&player),
        attacking_player: Some(&player),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut total = 0i64;
    for _ in 0..SAMPLES {
        total += count_of(&entity_drops("minecraft:blaze", &ctx, &mut rng), "minecraft:blaze_rod");
    }
    let mean = total as f64 / SAMPLES as f64;
    assert!((mean - 2.0).abs() < 0.05, "blaze rod looting III mean {mean} (expected ~2.0)");
}

#[test]
fn cow_beef_smelts_when_on_fire() {
    let mut rng = StdRng::seed_from_u64(104);
    let cold = EntityInfo {
        type_name: Some("minecraft:cow"),
        is_living: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&cold),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    // pool1: beef uniform 1..3 (mean 2.0) raw; pool0 leather 0..2 (mean 1.0).
    let mut beef = 0i64;
    let mut leather = 0i64;
    for _ in 0..SAMPLES {
        let drops = entity_drops("minecraft:cow", &ctx, &mut rng);
        assert!(!has(&drops, "minecraft:cooked_beef"));
        beef += count_of(&drops, "minecraft:beef");
        leather += count_of(&drops, "minecraft:leather");
    }
    let b = beef as f64 / SAMPLES as f64;
    let l = leather as f64 / SAMPLES as f64;
    assert!((b - 2.0).abs() < 0.03, "raw beef mean {b}");
    assert!((l - 1.0).abs() < 0.03, "leather mean {l}");

    // On fire: `furnace_smelt` (guarded by `is_on_fire`) → cooked_beef, same
    // 1..3 count. Verifies both the flag predicate and the smelt map
    // (beef → cooked_beef, SmeltItemFunction use_input_count).
    let burning = EntityInfo {
        type_name: Some("minecraft:cow"),
        is_living: true,
        flags: mc_loot::EntityFlagsState {
            is_on_fire: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&burning),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut cooked = 0i64;
    for _ in 0..SAMPLES {
        let drops = entity_drops("minecraft:cow", &ctx, &mut rng);
        assert!(!has(&drops, "minecraft:beef"), "on fire the beef smelts: {drops:?}");
        cooked += count_of(&drops, "minecraft:cooked_beef");
    }
    let c = cooked as f64 / SAMPLES as f64;
    assert!((c - 2.0).abs() < 0.03, "cooked beef mean {c}");

    // Fire Aspect on the direct attacker (smelts_loot tag) smelts too.
    let fire_aspect = enchanted("minecraft:iron_sword", &[("fire_aspect", 1)]);
    let direct = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        equipment: mc_loot::EntityEquipment::of(None, None, None, None, None, Some(&fire_aspect), None, None),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&cold),
        direct_attacker: Some(&direct),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let drops = entity_drops("minecraft:cow", &ctx, &mut rng);
    assert!(has(&drops, "minecraft:cooked_beef"), "fire aspect smelts: {drops:?}");
    assert!(!has(&drops, "minecraft:beef"));

    // On fire + looting III: count 1..3 (mean 2) then +1.5 → 3.5.
    let looting = only("minecraft:looting", 3);
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&burning),
        attacker: Some(&player),
        attacking_player: Some(&player),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut cooked = 0i64;
    for _ in 0..SAMPLES {
        cooked += count_of(&entity_drops("minecraft:cow", &ctx, &mut rng), "minecraft:cooked_beef");
    }
    let c = cooked as f64 / SAMPLES as f64;
    assert!((c - 3.5).abs() < 0.06, "cooked beef looting III mean {c}");
}

#[test]
fn sheep_wool_follows_color_subtable() {
    let mut rng = StdRng::seed_from_u64(105);
    let color = |name: &'static str| {
        move |c: &str| -> Option<serde_json::Value> {
            if c == "minecraft:sheep/color" {
                Some(json!(name))
            } else {
                None
            }
        }
    };

    // `entities/sheep.json` pool1 dispatches on
    // `components.minecraft:sheep/color` + `type_specific {sheep, sheared:
    // false}` to `entities/sheep/<color>` (each a single 1-count wool pool).
    let red = color("red");
    let sheep = EntityInfo {
        type_name: Some("minecraft:sheep"),
        is_living: true,
        sheared: Some(false),
        components: Some(&red),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&sheep),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let drops = entity_drops("minecraft:sheep", &ctx, &mut rng);
    assert_eq!(count_of(&drops, "minecraft:red_wool"), 1, "{drops:?}");
    assert!(!has(&drops, "minecraft:white_wool"));

    let white = color("white");
    let sheep = EntityInfo {
        type_name: Some("minecraft:sheep"),
        is_living: true,
        sheared: Some(false),
        components: Some(&white),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&sheep),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let drops = entity_drops("minecraft:sheep", &ctx, &mut rng);
    assert_eq!(count_of(&drops, "minecraft:white_wool"), 1, "{drops:?}");

    // Sheared: the dispatch conditions require `sheared: false` → no wool
    // (mutton still drops — pool0 uniform 1..2, mean 1.5).
    let sheep = EntityInfo {
        type_name: Some("minecraft:sheep"),
        is_living: true,
        sheared: Some(true),
        components: Some(&white),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&sheep),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut mutton = 0i64;
    for _ in 0..SAMPLES {
        let drops = entity_drops("minecraft:sheep", &ctx, &mut rng);
        assert!((1..=2).contains(&count_of(&drops, "minecraft:mutton")) || !has(&drops, "minecraft:mutton"));
        if !drops.is_empty() {
            assert!(!has(&drops, "minecraft:white_wool"), "sheared sheep drops no wool: {drops:?}");
        }
        mutton += count_of(&drops, "minecraft:mutton");
    }
    let m = mutton as f64 / SAMPLES as f64;
    assert!((m - 1.5).abs() < 0.03, "mutton mean {m}");
}

#[test]
fn wither_skeleton_skull_with_enchanted_bonus() {
    let mut rng = StdRng::seed_from_u64(106);
    let this = EntityInfo {
        type_name: Some("minecraft:wither_skeleton"),
        is_living: true,
        ..Default::default()
    };
    let looting_none = only("minecraft:looting", 0);
    let player_none = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting_none),
        ..Default::default()
    };
    let looting3 = only("minecraft:looting", 3);
    let player3 = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting3),
        ..Default::default()
    };

    // Not killed by a player: pool2 (skull) is gated → never drops.
    let mob = EntityInfo {
        type_name: Some("minecraft:skeleton"),
        is_living: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&mob),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    for _ in 0..5_000 {
        assert!(!has(
            &entity_drops("minecraft:wither_skeleton", &ctx, &mut rng),
            "minecraft:wither_skeleton_skull"
        ));
    }

    // Player kill: `random_chance_with_enchanted_bonus` unenchanted 0.025,
    // linear base 0.035 + 0.01/level above the first → level 3 = 0.055.
    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&player_none),
        attacking_player: Some(&player_none),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut skulls = 0i64;
    for _ in 0..SAMPLES {
        if has(
            &entity_drops("minecraft:wither_skeleton", &ctx, &mut rng),
            "minecraft:wither_skeleton_skull",
        ) {
            skulls += 1;
        }
    }
    let rate = skulls as f64 / SAMPLES as f64;
    assert!((rate - 0.025).abs() < 0.006, "skull rate {rate} (expected ~0.025)");

    let ctx = LootContext {
        this_entity: Some(&this),
        attacker: Some(&player3),
        attacking_player: Some(&player3),
        origin: Some([0.0, 64.0, 0.0]),
        ..Default::default()
    };
    let mut skulls = 0i64;
    for _ in 0..SAMPLES {
        if has(
            &entity_drops("minecraft:wither_skeleton", &ctx, &mut rng),
            "minecraft:wither_skeleton_skull",
        ) {
            skulls += 1;
        }
    }
    let rate = skulls as f64 / SAMPLES as f64;
    assert!((rate - 0.055).abs() < 0.006, "looting III skull rate {rate} (expected ~0.055)");
}

/// Every shipped `entities/**` table parses (implicit: `LootTables::vanilla()`
/// is `Err` on any bad table) and evaluates without panicking, both with an
/// empty context and with a context rich enough to exercise every predicate
/// kind the tables use (flags, equipment, components, type_specific, vehicle,
/// damage source, killed_by_player).
#[test]
fn all_entity_tables_parse_and_roll() {
    let tables = mc_loot::LootTables::vanilla().expect("vanilla tables parse");
    let names: Vec<&str> = tables
        .iter()
        .map(|(n, _)| n)
        .filter(|n| n.starts_with("minecraft:entities/"))
        .collect();
    // 94 top-level mob tables + 16 sheep color subtables (26.4).
    assert_eq!(names.len(), 110, "entity table count");
    assert!(tables.get("minecraft:entities/sheep/white").is_some());
    assert!(tables.get("minecraft:entities/zombie").is_some());

    let mut rng = StdRng::seed_from_u64(107);
    let empty = LootContext::default();
    for name in &names {
        let _ = mc_loot::eval_table_with_tables(
            tables.get(name).unwrap(),
            &empty,
            Some(tables),
            &mut rng,
        );
    }

    // "Hits everything" context: flags on, sheep unsheared, slime size 4,
    // raider captain, a passenger, a mounted vehicle, all slots equipped with
    // a smelts_loot sword, and a damage source that is a direct projectile.
    let comps = |n: &str| -> Option<serde_json::Value> {
        match n {
            "minecraft:sheep/color" => Some(json!("white")),
            "minecraft:frog/variant" => Some(json!("minecraft:warm")),
            _ => None,
        }
    };
    let effects = |n: &str| -> Option<mc_loot::ActiveEffect> {
        if n == "minecraft:poison" {
            Some(mc_loot::ActiveEffect {
                amplifier: 0,
                duration: 100,
                ambient: false,
                visible: true,
            })
        } else {
            None
        }
    };
    let sword = enchanted("minecraft:diamond_sword", &[("fire_aspect", 2), ("looting", 3)]);
    let looting = only("minecraft:looting", 3);
    let vehicle = EntityInfo {
        type_name: Some("minecraft:chicken"),
        is_living: true,
        ..Default::default()
    };
    let passenger = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        flags: mc_loot::EntityFlagsState {
            is_baby: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let attackers = [passenger];
    let direct = EntityInfo {
        type_name: Some("minecraft:fireball"),
        is_living: false,
        ..Default::default()
    };
    let source = EntityInfo {
        type_name: Some("minecraft:frog"),
        is_living: true,
        components: Some(&comps),
        ..Default::default()
    };
    let victim = EntityInfo {
        lightning_fire: None,
        type_name: Some("minecraft:zombie"),
        is_living: true,
        enchantment_level: Some(&looting),
        flags: mc_loot::EntityFlagsState {
            is_on_ground: true,
            is_on_fire: true,
            is_sneaking: true,
            is_sprinting: true,
            is_swimming: true,
            is_flying: true,
            is_baby: true,
            is_in_water: true,
            is_fall_flying: true,
        },
        equipment: mc_loot::EntityEquipment::of(
            Some(&sword),
            Some(&sword),
            Some(&sword),
            Some(&sword),
            Some(&sword),
            Some(&sword),
            Some(&sword),
            Some(&sword),
        ),
        vehicle: Some(&vehicle),
        passengers: &attackers,
        targeted_entity: Some(&vehicle),
        slime_size: Some(4),
        raider: Some(mc_loot::RaiderState {
            has_raid: true,
            is_captain: true,
        }),
        sheared: Some(false),
        fishing_open_water: None,
        struck_entities: &[],
        looking_at: None,
        is_jockey: true,
        xp_level: 10,
        spectator: false,
        pos: Some([0.5, 64.0, 0.5]),
        dimension: Some("minecraft:overworld"),
        components: Some(&comps),
        effects: Some(&effects),
    };
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        enchantment_level: Some(&looting),
        equipment: mc_loot::EntityEquipment::of(
            None,
            None,
            None,
            None,
            None,
            Some(&sword),
            None,
            None,
        ),
        ..Default::default()
    };
    let ds = mc_loot::DamageSourceInfo {
        damage_type: Some("minecraft:arrow"),
        direct_entity: Some(&direct),
        source_entity: Some(&source),
        is_direct: true,
    };
    let block_at = |_x: i32, _y: i32, _z: i32| None;
    let rich = LootContext {
        this_entity: Some(&victim),
        attacker: Some(&player),
        direct_attacker: Some(&direct),
        attacking_player: Some(&player),
        damage_source: Some(&ds),
        origin: Some([0.5, 64.0, 0.5]),
        block_at_pos: Some(&block_at),
        ..Default::default()
    };
    for name in &names {
        for _ in 0..3 {
            let _ = mc_loot::eval_table_with_tables(
                tables.get(name).unwrap(),
                &rich,
                Some(tables),
                &mut rng,
            );
        }
    }
}

/// Every `minecraft:loot_table` reference inside an `entities/**` table must
/// resolve in the same map — an unresolved reference silently drops nothing
/// (`LootTables::get` returns `None`), which would hide real drops (e.g. the
/// sheep color dispatch tables).
#[test]
fn entity_loot_table_references_resolve() {
    let tables = mc_loot::LootTables::vanilla().expect("vanilla tables");

    fn walk(entry: &mc_loot::Entry, missing: &mut Vec<String>) {
        use mc_loot::Entry;
        match entry {
            Entry::Item(_) | Entry::Empty(_) | Entry::Dynamic(_) | Entry::Tag(_) | Entry::Slot(_) => {}
            Entry::TableRef(s) => match &s.inner.table {
                mc_loot::NestedTable::Ref(name) => missing.push(name.clone()),
                // 26.3 writes holder sets: a list of nested tables
                // (`NestedLootTable`).
                mc_loot::NestedTable::List(list) => {
                    for nested in list {
                        if let mc_loot::NestedTable::Ref(name) = nested {
                            missing.push(name.clone());
                        }
                    }
                }
                mc_loot::NestedTable::Inline(_) => {}
            },
            Entry::Alternatives { children, .. }
            | Entry::Group { children, .. }
            | Entry::Sequence { children, .. } => {
                for c in children {
                    walk(c, missing);
                }
            }
        }
    }

    let mut refs = Vec::new();
    for (name, table) in tables.iter() {
        if !name.starts_with("minecraft:entities/") {
            continue;
        }
        for pool in &table.pools {
            for e in &pool.entries {
                walk(e, &mut refs);
            }
        }
    }
    assert!(!refs.is_empty(), "entity tables must reference nested tables");
    for r in &refs {
        assert!(tables.get(r).is_some(), "unresolved loot_table reference `{r}`");
    }
    // Sheep: all 16 color subtables are reachable.
    assert_eq!(refs.iter().filter(|r| r.starts_with("minecraft:entities/sheep/")).count(), 16);

    // `shearing/**` tables resolve the same way (`Sheep.shear` dispatch:
    // `minecraft:shearing/sheep` → one `shearing/sheep/<color>` per color,
    // `shearing/mooshroom` → per variant).
    let mut shear_refs = Vec::new();
    for (name, table) in tables.iter() {
        if !name.starts_with("minecraft:shearing/") {
            continue;
        }
        for pool in &table.pools {
            for e in &pool.entries {
                walk(e, &mut shear_refs);
            }
        }
    }
    for r in &shear_refs {
        assert!(tables.get(r).is_some(), "unresolved loot_table reference `{r}`");
    }
    assert_eq!(
        shear_refs
            .iter()
            .filter(|r| r.starts_with("minecraft:shearing/sheep/"))
            .count(),
        16
    );
    assert_eq!(
        shear_refs
            .iter()
            .filter(|r| r.starts_with("minecraft:shearing/mooshroom/"))
            .count(),
        2
    );
}

/// `Sheep.shear`'s drop table (`minecraft:shearing/sheep`) rolls 1-3 wool of
/// the sheep's `minecraft:sheep/color` component (white here) — the
/// `alternatives` dispatch only fires when `type_specific.sheared` is false.
#[test]
fn sheep_shearing_table_rolls_colored_wool() {
    let tables = mc_loot::LootTables::vanilla().expect("vanilla tables");
    let table = tables.get("minecraft:shearing/sheep").expect("shearing/sheep");
    let components = |name: &str| -> Option<serde_json::Value> {
        (name == "minecraft:sheep/color").then(|| json!("white"))
    };
    let mut rng = StdRng::seed_from_u64(7);
    let mut totals = std::collections::BTreeSet::new();
    for _ in 0..200 {
        let info = EntityInfo {
            type_name: Some("minecraft:sheep"),
            is_living: true,
            sheared: Some(false),
            components: Some(&components),
            ..Default::default()
        };
        let ctx = LootContext { this_entity: Some(&info), ..Default::default() };
        let drops = mc_loot::eval_table_with_tables(table, &ctx, Some(tables), &mut rng);
        // Each roll yields one single wool (`rolls` = the 1-3 count, one
        // stack per roll — vanilla adds one item entity per stack).
        for d in &drops {
            assert_eq!(d.item.name(), "minecraft:white_wool");
            assert_eq!(d.count, 1);
        }
        totals.insert(drops.len());
    }
    assert_eq!(
        *totals.iter().min().unwrap(),
        1,
        "uniform 1-3 must reach 1 (200 rolls)"
    );
    assert_eq!(
        *totals.iter().max().unwrap(),
        3,
        "uniform 1-3 must reach 3 (200 rolls)"
    );
}

#[test]
fn base_experience_rewards_match_vanilla() {
    let mut rng = StdRng::seed_from_u64(108);
    let ent = |name: &'static str| EntityInfo {
        type_name: Some(name),
        is_living: true,
        ..Default::default()
    };
    let xp = |name: &str, ctx: &LootContext<'_>, rng: &mut StdRng| base_experience_reward(name, ctx, &mut |n| rng.random_range(0..n));

    // Ghost/no-context mobs still return their base value.
    let ctx = LootContext::default();
    assert_eq!(xp("minecraft:zombie", &ctx, &mut rng), 5);
    assert_eq!(xp("minecraft:blaze", &ctx, &mut rng), 10);
    assert_eq!(xp("minecraft:wither", &ctx, &mut rng), 50);
    assert_eq!(xp("minecraft:endermite", &ctx, &mut rng), 3);
    assert_eq!(xp("minecraft:vex", &ctx, &mut rng), 3);
    assert_eq!(xp("minecraft:creeper", &ctx, &mut rng), 5);
    assert_eq!(xp("minecraft:evoker", &ctx, &mut rng), 10);
    assert_eq!(xp("minecraft:elder_guardian", &ctx, &mut rng), 10);
    assert_eq!(xp("minecraft:ravager", &ctx, &mut rng), 20);
    assert_eq!(xp("minecraft:piglin_brute", &ctx, &mut rng), 20);
    assert_eq!(xp("minecraft:ghast", &ctx, &mut rng), 5);
    assert_eq!(xp("minecraft:shulker", &ctx, &mut rng), 5);
    assert_eq!(xp("minecraft:piglin", &ctx, &mut rng), 5);
    assert_eq!(xp("minecraft:creaking", &ctx, &mut rng), 0);
    // Zero-reward classes (`LivingEntity` default / Mob xpReward 0).
    for zero in [
        "minecraft:armor_stand",
        "minecraft:bat",
        "minecraft:allay",
        "minecraft:iron_golem",
        "minecraft:snow_golem",
        "minecraft:copper_golem",
        "minecraft:villager",
        "minecraft:wandering_trader",
        "minecraft:ender_dragon",
        "minecraft:mannequin",
    ] {
        assert_eq!(xp(zero, &ctx, &mut rng), 0, "{zero}");
    }

    // Animals: 1 + nextInt(3) ∈ [1,3].
    for animal in ["minecraft:cow", "minecraft:sheep", "minecraft:pig", "minecraft:chicken", "minecraft:dolphin", "minecraft:squid"] {
        let this = ent(animal);
        let ctx = LootContext {
            this_entity: Some(&this),
            ..Default::default()
        };
        let mut seen = [0u32; 4];
        for _ in 0..3_000 {
            let v = xp(animal, &ctx, &mut rng);
            assert!((1..=3).contains(&v), "{animal} xp {v}");
            seen[v as usize] += 1;
        }
        assert!(seen[1] > 0 && seen[2] > 0 && seen[3] > 0, "{animal} histogram {seen:?}");
    }

    // Slime/magma cube scale with size.
    let slime = EntityInfo {
        type_name: Some("minecraft:slime"),
        is_living: true,
        slime_size: Some(4),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&slime),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:slime", &ctx, &mut rng), 4);
    assert_eq!(xp("minecraft:magma_cube", &ctx, &mut rng), 4);

    // Chicken jockey: flat 10.
    let jockey = EntityInfo {
        type_name: Some("minecraft:chicken"),
        is_living: true,
        is_jockey: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&jockey),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:chicken", &ctx, &mut rng), 10);

    // Baby zombie: `(int)(5 * 2.5)` = 12 (plus any equipment bonus).
    let baby = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        flags: mc_loot::EntityFlagsState {
            is_baby: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&baby),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:zombie", &ctx, &mut rng), 12);

    // `Mob.getBaseExperienceReward` equipment bonus: +1..3 per equipped,
    // non-kept slot (7 slots, saddle excluded) — zombie with 4 pieces of gear.
    let gear = stack("minecraft:iron_helmet", 1);
    let equipped = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        equipment: mc_loot::EntityEquipment::of(
            Some(&gear),
            Some(&gear),
            Some(&gear),
            Some(&gear),
            None,
            None,
            None,
            None,
        ),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&equipped),
        ..Default::default()
    };
    for _ in 0..2_000 {
        let v = xp("minecraft:zombie", &ctx, &mut rng);
        assert!((9..=17).contains(&v), "equipped zombie xp {v} (5 + 4*(1..3))");
    }
    // Piglin/Hoglin skip the bonus (`getBaseExperienceReward` returns
    // `xpReward` outright) — even fully equipped.
    let piglin = EntityInfo {
        type_name: Some("minecraft:piglin"),
        is_living: true,
        equipment: mc_loot::EntityEquipment::of(
            Some(&gear),
            Some(&gear),
            Some(&gear),
            Some(&gear),
            None,
            Some(&gear),
            None,
            None,
        ),
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&piglin),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:piglin", &ctx, &mut rng), 5);
    let baby_hoglin = EntityInfo {
        type_name: Some("minecraft:hoglin"),
        is_living: true,
        flags: mc_loot::EntityFlagsState {
            is_baby: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&baby_hoglin),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:hoglin", &ctx, &mut rng), 3);

    // Player: `min(experienceLevel * 7, 100)`, gated on keepInventory and
    // spectator (Player).
    let player = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        xp_level: 12,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&player),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:player", &ctx, &mut rng), 84);
    let ctx = LootContext {
        this_entity: Some(&player),
        keep_inventory: true,
        ..Default::default()
    };
    assert_eq!(xp("minecraft:player", &ctx, &mut rng), 0);
    let spec = EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        xp_level: 30,
        spectator: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&spec),
        ..Default::default()
    };
    assert_eq!(xp("minecraft:player", &ctx, &mut rng), 0);
}

#[test]
fn only_non_babies_and_zombie_family_or_hoglin_drop_experience() {
    // LivingEntity.shouldDropExperience = !isBaby() (LivingEntity); Monster (Monster)
    // and Hoglin (Hoglin) return true; Tadpole (Tadpole) returns false.
    assert!(!mc_loot::should_drop_experience("minecraft:cow", true));
    assert!(mc_loot::should_drop_experience("minecraft:cow", false));
    // AbstractPiglin extends Monster (AbstractPiglin), so a baby piglin keeps its XP.
    assert!(mc_loot::should_drop_experience("minecraft:piglin", true));
    assert!(!mc_loot::should_drop_experience("minecraft:sulfur_cube", true));
    assert!(!mc_loot::should_drop_experience("minecraft:tadpole", false));
    assert!(mc_loot::should_drop_experience("minecraft:zombie", true));
    assert!(mc_loot::should_drop_experience("minecraft:husk", true));
    assert!(mc_loot::should_drop_experience("minecraft:hoglin", true));
}

#[test]
fn baby_zombie_xp_is_doubled_and_an_unequipped_mob_draws_nothing() {
    // Zombie: a baby's xpReward is (int)(5 * 2.5) = 12; no equipment, so no nextInt draw.
    let baby = EntityInfo {
        type_name: Some("minecraft:zombie"),
        is_living: true,
        flags: mc_loot::EntityFlagsState { is_baby: true, ..Default::default() },
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&baby),
        ..Default::default()
    };
    let mut draws = 0;
    let xp = base_experience_reward("minecraft:zombie", &ctx, &mut |_| {
        draws += 1;
        0
    });
    assert_eq!((xp, draws), (12, 0));
}
