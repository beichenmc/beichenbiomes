//! Native ZIP & datapack loot table support tests: overlay precedence,
//! `pack.mcmeta` overlays & `filter.block` masking, nested pack subtables,
//! runtime `PredicateLookup` (including vanilla predicate overrides & cycle
//! guards), pack `context_int_provider`, bare-string item modifier references,
//! and `weather_check` / `time_check` / `entity_scores`.

use mc_data::pack::{zip::build_zip, PackSource, PackStack};
use mc_loot::{
    eval_table_with_tables, parse_item_modifier, parse_predicate_condition, EntityTarget,
    ItemModifierLookup, LootCondition, LootContext, LootFunction, LootTables, PredicateLookup,
    PredicateResolve,
};
use rand::rngs::StdRng;
use rand::SeedableRng;
use rustc_hash::FxHashMap;
use serde_json::json;

struct MapPredicates(FxHashMap<String, Option<LootCondition>>);

impl PredicateLookup for MapPredicates {
    fn resolve_predicate(&self, name: &str) -> PredicateResolve<'_> {
        match self.0.get(name) {
            Some(Some(c)) => PredicateResolve::Found(c),
            Some(None) => PredicateResolve::Masked,
            None => PredicateResolve::NotOverridden,
        }
    }
}

struct MapModifiers(FxHashMap<String, LootFunction>);

impl ItemModifierLookup for MapModifiers {
    fn item_modifier(&self, name: &str) -> Option<&LootFunction> {
        self.0.get(name)
    }
}

#[test]
fn zip_datapack_loot_tables_overlays_filters_and_nested_refs() {
    let pack_a = build_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"description":"loot a","min_format":1,"max_format":200},"overlays":{"entries":[{"directory":"v26","min_format":120,"max_format":200}]}}"#,
            true,
        ),
        // Base stone override drops coal; overlay overrides it to drop diamond.
        (
            "data/minecraft/loot_table/blocks/stone.json",
            br#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:coal"}]}]}"#,
            true,
        ),
        (
            "v26/data/minecraft/loot_table/blocks/stone.json",
            br#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond"}]}]}"#,
            true,
        ),
        // Custom context_int_provider referenced by custom subtable.
        (
            "data/custom/context_int_provider/bonus.json",
            br#"3"#,
            true,
        ),
        (
            "data/custom/loot_table/sub/gems.json",
            br#"{"pools":[{"rolls":"custom:bonus","entries":[{"type":"minecraft:item","name":"minecraft:emerald"}]}]}"#,
            true,
        ),
        // Custom loot table nesting `custom:sub/gems` and using a bare-string item modifier ref.
        (
            "data/custom/loot_table/boss.json",
            br#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:loot_table","value":"custom:sub/gems"}],"functions":["custom:double"]}]}"#,
            true,
        ),
        // Malformed table is logged and skipped without breaking the rest.
        (
            "data/custom/loot_table/broken.json",
            br#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:nonexistent_type"}]}]}"#,
            true,
        ),
    ]);

    let pack_b = build_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"description":"filter dirt","min_format":1,"max_format":200},"filter":{"block":[{"namespace":"^minecraft$","path":"^loot_table/blocks/dirt\\.json$"}]}}"#,
            true,
        ),
    ]);

    let stack = PackStack::from_sources(vec![
        PackSource::from_zip_bytes("a.zip", pack_a).unwrap(),
        PackSource::from_zip_bytes("b.zip", pack_b).unwrap(),
    ]);

    let tables = LootTables::load_from_stack(&stack);
    assert!(tables.get("custom:broken").is_none(), "malformed table skipped");
    assert!(
        tables.get("minecraft:blocks/dirt").is_none(),
        "filter.block masks vanilla blocks/dirt"
    );
    assert!(
        tables.get("minecraft:blocks/cobblestone").is_some(),
        "unfiltered vanilla table stays present"
    );

    let mut rng = StdRng::seed_from_u64(42);
    let stone_drops = tables.named_table_drops("minecraft:blocks/stone", &LootContext::default(), &mut rng);
    assert_eq!(stone_drops.len(), 1);
    assert_eq!(stone_drops[0].item.name(), "minecraft:diamond");

    // Test nested custom subtable + custom context_int_provider (3 rolls) + bare-string item modifier (x2).
    let mut mods = FxHashMap::default();
    mods.insert(
        "custom:double".to_string(),
        parse_item_modifier(&json!({"function": "minecraft:set_count", "count": 2})).unwrap(),
    );
    let mod_lookup = MapModifiers(mods);
    let ctx = LootContext {
        item_modifiers: Some(&mod_lookup),
        ..Default::default()
    };
    let boss_drops = tables.named_table_drops("custom:boss", &ctx, &mut rng);
    let total_emeralds: i32 = boss_drops
        .iter()
        .filter(|s| s.item.name() == "minecraft:emerald")
        .map(|s| s.count)
        .sum();
    assert_eq!(total_emeralds, 6, "3 rolls * count 2 = 6 emeralds: {boss_drops:?}");
}

#[test]
fn predicate_lookup_supports_custom_refs_overrides_and_cycles() {
    let mut map = FxHashMap::default();
    map.insert(
        "custom:is_raining".to_string(),
        Some(parse_predicate_condition(&json!({"condition": "minecraft:weather_check", "raining": true})).unwrap()),
    );
    // Self-referential cycle must evaluate false without stack overflow.
    map.insert(
        "custom:loop".to_string(),
        Some(parse_predicate_condition(&json!({"condition": "minecraft:reference", "name": "custom:loop"})).unwrap()),
    );
    let preds = MapPredicates(map);

    let table = mc_loot::parse_table(&json!({
        "pools": [
            {
                "rolls": 1,
                "conditions": ["custom:is_raining"],
                "entries": [{"type": "minecraft:item", "name": "minecraft:prismarine_shard"}]
            },
            {
                "rolls": 1,
                "conditions": [{"condition": "minecraft:reference", "name": "custom:loop"}],
                "entries": [{"type": "minecraft:item", "name": "minecraft:bedrock"}]
            }
        ]
    }))
    .unwrap();

    let mut rng = StdRng::seed_from_u64(7);
    let dry_ctx = LootContext {
        predicates: Some(&preds),
        raining: Some(false),
        ..Default::default()
    };
    assert!(eval_table_with_tables(&table, &dry_ctx, None, &mut rng).is_empty());

    let wet_ctx = LootContext {
        predicates: Some(&preds),
        raining: Some(true),
        ..Default::default()
    };
    let drops = eval_table_with_tables(&table, &wet_ctx, None, &mut rng);
    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].item.name(), "minecraft:prismarine_shard");
}

#[test]
fn weather_time_and_entity_scores_conditions_evaluate() {
    let table = mc_loot::parse_table(&json!({
        "pools": [
            {
                "rolls": 1,
                "conditions": [
                    {"condition": "minecraft:weather_check", "raining": true, "thundering": true},
                    {"condition": "minecraft:time_check", "value": {"min": 13000, "max": 23000}, "period": 24000},
                    {"condition": "minecraft:entity_scores", "entity": "this", "scores": {"kills": {"min": 5}}}
                ],
                "entries": [{"type": "minecraft:item", "name": "minecraft:nether_star"}]
            }
        ]
    }))
    .unwrap();

    let mut rng = StdRng::seed_from_u64(99);
    let low_score = |target: EntityTarget, obj: &str| match (target, obj) {
        (EntityTarget::This, "kills") => Some(3),
        _ => None,
    };
    let high_score = |target: EntityTarget, obj: &str| match (target, obj) {
        (EntityTarget::This, "kills") => Some(10),
        _ => None,
    };

    // Score too low -> fails.
    let ctx_fail = LootContext {
        raining: Some(true),
        thundering: Some(true),
        day_time: Some(48_000 + 15_000),
        entity_score: Some(&low_score),
        ..Default::default()
    };
    assert!(eval_table_with_tables(&table, &ctx_fail, None, &mut rng).is_empty());

    // All three pass (day_time wraps modulo 24000 to 15000).
    let ctx_pass = LootContext {
        raining: Some(true),
        thundering: Some(true),
        day_time: Some(48_000 + 15_000),
        entity_score: Some(&high_score),
        ..Default::default()
    };
    let drops = eval_table_with_tables(&table, &ctx_pass, None, &mut rng);
    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].item.name(), "minecraft:nether_star");
}
