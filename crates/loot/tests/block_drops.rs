//! Behavioural tests for `block_drops` against vanilla block loot tables.

use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::item::Item;
use mc_data::synced;
use mc_loot::{
    block_drops, enchantment_level, has_correct_tool_for_drops, EMPTY_STACK,
};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;

fn state(name: &str) -> BlockState {
    state_from_name_and_props(name, &[]).unwrap()
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).unwrap(),
        count,
        patch: DataComponentPatch::default(),
    }
}

/// Tool with `minecraft:enchantments` = `[(enchantment id, level)]`.
/// Ids on the wire are plain `minecraft:enchantment` synced-registry indices
/// (`Enchantment.STREAM_CODEC` = `ByteBufCodecs.holderRegistry`).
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

fn names(drops: &[ItemStack]) -> Vec<(&'static str, i32)> {
    drops.iter().map(|s| (s.item.name(), s.count)).collect()
}

#[test]
fn stone_with_wooden_pickaxe_drops_cobblestone() {
    let mut rng = StdRng::seed_from_u64(1);
    let pick = stack("minecraft:wooden_pickaxe", 1);
    let drops = block_drops(state("minecraft:stone"), Some(&pick), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:cobblestone", 1)]);
}

#[test]
fn stone_by_hand_drops_nothing() {
    // `hasCorrectToolForDrops` gate (ServerPlayerGameMode.destroyBlock):
    // stone requiresCorrectToolForDrops and the empty hand has no `tool`
    // component → playerDestroy never evaluates the table.
    let mut rng = StdRng::seed_from_u64(2);
    assert!(!has_correct_tool_for_drops(
        state("minecraft:stone"),
        Some(&EMPTY_STACK)
    ));
    assert!(block_drops(state("minecraft:stone"), Some(&EMPTY_STACK), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng).is_empty());
    // stone is still in `mineable/pickaxe` — a wooden pickaxe IS a correct tool
    // for it (stone has no incorrect_for_wooden_tool tier requirement).
    assert!(has_correct_tool_for_drops(
        state("minecraft:stone"),
        Some(&stack("minecraft:wooden_pickaxe", 1))
    ));
    // …but a wooden pickaxe is NOT correct for obsidian.
    assert!(!has_correct_tool_for_drops(
        state("minecraft:obsidian"),
        Some(&stack("minecraft:wooden_pickaxe", 1))
    ));
    assert!(block_drops(
        state("minecraft:obsidian"),
        Some(&stack("minecraft:wooden_pickaxe", 1)),
        None,
        Some(&mc_loot::PRESENT_ENTITY),
        &mut rng
    )
    .is_empty());
}

#[test]
fn stone_non_player_break_drops_without_tool() {
    // `tool: None` = vanilla's `dropResources` / non-player path — no harvest
    // gate, TOOL behaves as ItemStack.EMPTY.
    let mut rng = StdRng::seed_from_u64(3);
    let drops = block_drops(state("minecraft:stone"), None, None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:cobblestone", 1)]);
}

#[test]
fn grass_block_drops_dirt() {
    let mut rng = StdRng::seed_from_u64(4);
    let drops = block_drops(state("minecraft:grass_block"), None, None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:dirt", 1)]);
    // silk touch lifts the grass block itself
    let silk = enchanted("minecraft:diamond_shovel", &[("silk_touch", 1)]);
    let drops = block_drops(state("minecraft:grass_block"), Some(&silk), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:grass_block", 1)]);
}

#[test]
fn glass_needs_silk_touch() {
    let mut rng = StdRng::seed_from_u64(5);
    assert!(
        block_drops(state("minecraft:glass"), Some(&EMPTY_STACK), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng).is_empty(),
        "glass should drop nothing without silk touch"
    );
    let silk = enchanted("minecraft:diamond_pickaxe", &[("silk_touch", 1)]);
    let drops = block_drops(state("minecraft:glass"), Some(&silk), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:glass", 1)]);
    assert_eq!(enchantment_level(&silk, "minecraft:silk_touch"), 1);
}

#[test]
fn diamond_ore_fortune_distribution() {
    let mut rng = StdRng::seed_from_u64(6);
    // plain pickaxe: exactly 1 diamond
    let iron = stack("minecraft:iron_pickaxe", 1);
    let drops = block_drops(state("minecraft:diamond_ore"), Some(&iron), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:diamond", 1)]);

    // fortune III: ore_drops formula → count = 1 * (bonus+1),
    // bonus = max(nextInt(level+2)-1, 0) ∈ {0,0,1,2,3} → count ∈ {1,2,3,4},
    // P(1)=2/5, P(2..4)=1/5 → E = 2.2
    let f3 = enchanted("minecraft:iron_pickaxe", &[("fortune", 3)]);
    let n = 20_000;
    let mut hist = [0u32; 5];
    for _ in 0..n {
        let drops = block_drops(state("minecraft:diamond_ore"), Some(&f3), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].item.name(), "minecraft:diamond");
        assert!((1..=4).contains(&drops[0].count));
        hist[drops[0].count as usize] += 1;
    }
    let mean = (1..=4).map(|c| c as f64 * hist[c] as f64).sum::<f64>() / n as f64;
    assert!(hist[0] == 0, "count 0 seen");
    assert!(
        (mean - 2.2).abs() < 0.05,
        "fortune III mean {mean} (expected ~2.2), hist {hist:?}"
    );
}

#[test]
fn diamond_ore_silk_drops_ore_block() {
    let mut rng = StdRng::seed_from_u64(7);
    let silk = enchanted("minecraft:iron_pickaxe", &[("silk_touch", 1), ("fortune", 3)]);
    let drops = block_drops(state("minecraft:diamond_ore"), Some(&silk), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:diamond_ore", 1)]);
}

#[test]
fn oak_leaves_sapling_chance() {
    let mut rng = StdRng::seed_from_u64(8);
    // No shears/silk: sapling ~5%, stick ~2% (1-2 count), apple ~0.5%.
    let n = 40_000;
    let (mut sapling, mut sticks, mut apples, mut leaves) = (0u32, 0u32, 0u32, 0u32);
    for _ in 0..n {
        for d in block_drops(state("minecraft:oak_leaves"), Some(&EMPTY_STACK), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng) {
            match d.item.name() {
                "minecraft:oak_sapling" => sapling += 1,
                "minecraft:stick" => sticks += 1,
                "minecraft:apple" => apples += 1,
                "minecraft:oak_leaves" => leaves += 1,
                other => panic!("unexpected drop {other}"),
            }
        }
    }
    assert_eq!(leaves, 0, "leaves should not drop without shears/silk");
    let (s, t, a) = (sapling as f64 / n as f64, sticks as f64 / n as f64, apples as f64 / n as f64);
    assert!((s - 0.05).abs() < 0.01, "sapling rate {s}");
    assert!((t - 0.02).abs() < 0.01, "stick rate {t}");
    assert!((a - 0.005).abs() < 0.005, "apple rate {a}");

    // Shears → the leaf block itself, and pool 2/3 (sticks/apples) are gated
    // by inverted(shears-or-silk) → exactly one oak_leaves stack.
    let shears = stack("minecraft:shears", 1);
    let drops = block_drops(state("minecraft:oak_leaves"), Some(&shears), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:oak_leaves", 1)]);
}

#[test]
fn explosion_decay_reduces_drops() {
    // glowstone: 2-4 dust, limit 4, explosion_decay — radius 4 → each dust
    // survives with p=1/4.
    let mut rng = StdRng::seed_from_u64(9);
    let mut total = 0u32;
    let n = 4_000;
    for _ in 0..n {
        for d in block_drops(
            state("minecraft:glowstone"),
            None,
            Some(4.0),
            Some(&mc_loot::PRESENT_ENTITY),
            &mut rng,
        ) {
            assert_eq!(d.item.name(), "minecraft:glowstone_dust");
            total += d.count as u32;
        }
    }
    let mean = total as f64 / n as f64;
    // E[count] without decay = 3; with p=0.25 survival → ~0.75.
    assert!((0.5..=1.0).contains(&mean), "decayed mean {mean}");
}

#[test]
fn snow_layers_scale_with_height() {
    let mut rng = StdRng::seed_from_u64(10);
    // `layers` property drives snowball count via block_state_property
    // alternatives. Snow requires_correct_tool (shovel), so use the non-player
    // path (tool: None ≈ dropResources's ItemStack.EMPTY).
    let l2 = state_from_name_and_props("minecraft:snow", &[("layers", "2")]).unwrap();
    let drops = block_drops(l2, None, None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:snowball", 2)]);
    let l8 = state_from_name_and_props("minecraft:snow", &[("layers", "8")]).unwrap();
    let drops = block_drops(l8, None, None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:snowball", 8)]);
    // player break without a shovel: gated out (no drops)
    assert!(block_drops(l2, Some(&EMPTY_STACK), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng).is_empty());
    // silk-touch shovel drops the snow layer item itself
    let silk_shovel = enchanted("minecraft:diamond_shovel", &[("silk_touch", 1)]);
    let drops = block_drops(l2, Some(&silk_shovel), None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:snow", 2)]);
}

/// `snow.json` has a `this` entity_properties condition (`LootItemEntityPropertyCondition` with no entity
/// fails). `Block.dropResources(state, level, pos)` passes a null entity (neighbour updates, shape pops, fluid,
/// pistons), so those drops are empty; an entity-caused break (`Block.getDrops` with the player/explosion)
/// yields the snowballs.
#[test]
fn snow_drops_need_a_destroying_entity() {
    let mut rng = StdRng::seed_from_u64(11);
    let l4 = state_from_name_and_props("minecraft:snow", &[("layers", "4")]).unwrap();
    assert!(block_drops(l4, None, None, None, &mut rng).is_empty());
    let drops = block_drops(l4, None, None, Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    assert_eq!(names(&drops), vec![("minecraft:snowball", 4)]);
}

#[test]
fn all_vanilla_tables_parse_and_eval() {
    // Every shipped block table parses; evaluating each once with the empty
    // tool must not panic (world-context conditions just evaluate false).
    let tables = mc_loot::LootTables::vanilla().expect("vanilla tables");
    // Block + entity (+ the nested gameplay/fishing table the guardians use)
    // tables share one map.
    // 26.4 ships 1226 block tables (26.3 had 1201).
    assert_eq!(
        tables.iter().filter(|(n, _)| n.starts_with("minecraft:blocks/")).count(),
        1226
    );
    assert_eq!(
        tables.iter().filter(|(n, _)| n.starts_with("minecraft:entities/")).count(),
        110
    );
    let mut rng = StdRng::seed_from_u64(11);
    let ctx = mc_loot::LootContext {
        tool: Some(&EMPTY_STACK),
        this_entity: Some(&mc_loot::PRESENT_ENTITY),
        ..Default::default()
    };
    for (name, table) in tables.iter() {
        let _ = mc_loot::eval_table_with_tables(table, &ctx, Some(tables), &mut rng);
        let _ = name;
    }
}
