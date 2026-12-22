//! `interacting_entity` is `LootContextParams.INTERACTING_ENTITY` (`LootContext`), the player that used the
//! item in a `block_interact` context (`LootContextParamSets.BLOCK_INTERACT`, `Block`). An entity
//! condition on it reads only that entity; `this` is a different parameter.

use mc_loot::{eval_table, parse_table, EntityInfo, LootContext};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::json;

/// Dirt, but only when an entity condition on the interacting entity holds (presence, no predicate).
fn dirt_when_interacting() -> mc_loot::LootTable {
    parse_table(&json!({
        "type": "minecraft:block_interact",
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:dirt",
                "conditions": [{ "condition": "minecraft:entity_properties", "entity": "interacting_entity" }]
            }]
        }]
    }))
    .expect("the table parses")
}

#[test]
fn an_interacting_entity_condition_reads_the_interacting_entity_only() {
    let table = dirt_when_interacting();
    let player = EntityInfo { type_name: Some("minecraft:player"), is_living: true, ..Default::default() };
    let mut rng = StdRng::seed_from_u64(7);

    let interacting = LootContext { interacting_entity: Some(&player), ..Default::default() };
    let drops = eval_table(&table, &interacting, &mut rng);
    assert_eq!(drops.iter().map(|s| (s.item.name(), s.count)).collect::<Vec<_>>(), vec![("minecraft:dirt", 1)]);

    let as_this = LootContext { this_entity: Some(&player), ..Default::default() };
    let drops = eval_table(&table, &as_this, &mut rng);
    assert!(drops.is_empty(), "THIS_ENTITY is not INTERACTING_ENTITY: {drops:?}");

    let alone = LootContext::default();
    assert!(eval_table(&table, &alone, &mut rng).is_empty());
}
