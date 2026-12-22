//! `minecraft:limit_count` (`LimitCount`) clamps the stack count through
//! `IntLimit.clamp` (`IntLimit`). The two-sided form is `Mth.clamp`
//! (`Mth`): `min(max(value, lo), hi)`, so an inverted range yields `hi` and never
//! panics. Expectations are derived from those sources, so these are regression guards, not a
//! vanilla oracle comparison (rule 20).

use mc_data::item::Item;
use mc_loot::{apply_item_modifier, parse_item_modifier, LootContext};
use mc_protocol::item::{DataComponentPatch, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

fn stack(count: i32) -> ItemStack {
    ItemStack { item: Item::from_name("minecraft:stone").unwrap(), count, patch: DataComponentPatch::default() }
}

/// Apply `limit_count` with `lim` to a stack of `count` and return the resulting count.
fn limit(lim: Value, count: i32) -> i32 {
    let json = json!({"function": "minecraft:limit_count", "limit": lim});
    let f = parse_item_modifier(&json).unwrap_or_else(|e| panic!("parse {json}: {e:?}"));
    let mut rng = StdRng::seed_from_u64(7);
    let ctx = LootContext::default();
    apply_item_modifier(&f, stack(count), &ctx, None, mc_rules::enchant::registry(), &mut rng).count
}

#[test]
fn both_bounds_clamp_the_count() {
    let both = |c| limit(json!({"min": 2, "max": 4}), c);
    assert_eq!(both(1), 2);
    assert_eq!(both(3), 3);
    assert_eq!(both(9), 4);
}

#[test]
fn an_inverted_range_yields_the_max_without_panicking() {
    // Mth.clamp(v, 5, 3) = min(max(v, 5), 3) = 3 for every v.
    let inverted = |c| limit(json!({"min": 5, "max": 3}), c);
    assert_eq!(inverted(1), 3);
    assert_eq!(inverted(4), 3);
    assert_eq!(inverted(9), 3);
}

#[test]
fn one_sided_limits_only_raise_or_only_lower() {
    assert_eq!(limit(json!({"min": 2}), 1), 2);
    assert_eq!(limit(json!({"min": 2}), 9), 9);
    assert_eq!(limit(json!({"max": 4}), 9), 4);
    assert_eq!(limit(json!({"max": 4}), 1), 1);
}

#[test]
fn an_empty_limit_leaves_the_count_alone() {
    assert_eq!(limit(json!({}), 7), 7);
}

#[test]
fn a_bare_number_is_not_a_limit() {
    // IntLimit.CODEC is a record over optional `min` and `max` only (IntLimit).
    assert!(parse_item_modifier(&json!({"function": "minecraft:limit_count", "limit": 3})).is_err());
}
