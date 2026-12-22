//! `minecraft:environment_attribute` number providers (`EnvironmentAttributeValue`). The
//! attribute name is validated against the `minecraft:environment_attribute` registry (the
//! `EnvironmentAttributes.CODEC` key), and the value comes from the context's lookup.

use mc_data::item::Item;
use mc_loot::{apply_item_modifier, parse_item_modifier, EnvironmentAttributeLookup, LootContext};
use mc_protocol::item::{DataComponentPatch, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::json;

const ATTRIBUTE: &str = "minecraft:gameplay/cat_waking_up_gift_chance";

/// A lookup that knows one attribute, at a fixed value.
struct Fixed(f32);

impl EnvironmentAttributeLookup for Fixed {
    fn value(&self, attribute: &str, _origin: Option<[f64; 3]>) -> Option<f32> {
        (attribute == ATTRIBUTE).then_some(self.0)
    }
}

fn stack(count: i32) -> ItemStack {
    ItemStack { item: Item::from_name("minecraft:stone").unwrap(), count, patch: DataComponentPatch::default() }
}

/// `set_count` to the environment attribute, applied with `lookup` in the context.
fn count_with(lookup: Option<&dyn EnvironmentAttributeLookup>) -> i32 {
    let json = json!({"function": "minecraft:set_count", "count": {"type": "minecraft:environment_attribute", "attribute": ATTRIBUTE}, "add": false});
    let f = parse_item_modifier(&json).unwrap_or_else(|e| panic!("parse {json}: {e:?}"));
    let ctx = LootContext { environment: lookup, ..Default::default() };
    let mut rng = StdRng::seed_from_u64(7);
    apply_item_modifier(&f, stack(1), &ctx, None, mc_rules::enchant::registry(), &mut rng).count
}

#[test]
fn the_provider_reads_the_context_lookup_value() {
    let lookup = Fixed(3.0);
    assert_eq!(count_with(Some(&lookup)), 3);
}

#[test]
fn an_unresolved_attribute_reads_zero() {
    // The lookup does not know the attribute: the node reads 0.0 (`resolve_environment`).
    let lookup = Fixed(9.0);
    let json = json!({"function": "minecraft:set_count", "count": {"type": "minecraft:environment_attribute", "attribute": "minecraft:gameplay/bees_stay_in_hive"}, "add": false});
    let f = parse_item_modifier(&json).expect("parse");
    let ctx = LootContext { environment: Some(&lookup), ..Default::default() };
    let mut rng = StdRng::seed_from_u64(7);
    assert_eq!(apply_item_modifier(&f, stack(1), &ctx, None, mc_rules::enchant::registry(), &mut rng).count, 0);
}

#[test]
fn a_name_outside_the_environment_attribute_registry_is_a_parse_error() {
    let json = json!({"function": "minecraft:set_count", "count": {"type": "minecraft:environment_attribute", "attribute": "minecraft:not_an_attribute"}, "add": false});
    assert!(parse_item_modifier(&json).is_err());
}
