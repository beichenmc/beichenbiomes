//! JSON parsers for the predicate shapes advancement criteria use (`ContextAwarePredicate`
//! lists, `ItemPredicate`, `DamageSourcePredicate`, `MinMaxBounds.Ints`). They are the parsers
//! the loot tables use, so the advancement side and the loot side share one copy of each shape.

use serde_json::Value;

use crate::model::{
    self, Bounds, DamagePredicate, DamageSourcePredicate, DistancePredicate, EffectInstancePredicate,
    EntityPredicate, ItemPredicate, LocationPredicate, LootCondition, ParseError, PropertyMatcher,
};

/// A `ContextAwarePredicate` list, as advancements write it. 26.2 wrote a list
/// (`[{"condition": …}, …]`); 26.3 writes one condition object (`{"type": …}`,
/// `LootItemCondition.CODEC`), so a single object is read as a one-element list.
pub fn parse_condition_list(v: &Value) -> Result<Vec<LootCondition>, ParseError> {
    match v {
        Value::Array(arr) => arr.iter().map(model::parse_condition).collect(),
        Value::Object(_) | Value::String(_) => Ok(vec![model::parse_condition(v)?]),
        _ => Err(ParseError("predicate must be a list of conditions".into())),
    }
}

/// `ItemPredicate.CODEC`.
pub fn parse_item_predicate_json(v: &Value) -> Result<ItemPredicate, ParseError> {
    model::parse_item_predicate(v)
}

/// `DamageSourcePredicate.CODEC`.
pub fn parse_damage_source_json(v: &Value) -> Result<DamageSourcePredicate, ParseError> {
    model::parse_damage_source_predicate(v)
}

/// `MinMaxBounds.Ints.CODEC` (`{min?, max?}` or an exact int).
pub fn parse_int_bounds_json(v: &Value) -> Result<Bounds<i32>, ParseError> {
    model::parse_int_bounds(v)
}

/// `MinMaxBounds.Doubles.CODEC` (`advancement` `dealt`/`taken`/`distance` bounds).
pub fn parse_double_bounds_json(v: &Value) -> Result<Bounds<f64>, ParseError> {
    model::parse_double_bounds_json(v)
}

/// `DamagePredicate.CODEC` (`player_hurt_entity` / `entity_hurt_player`).
pub fn parse_damage_predicate_json(v: &Value) -> Result<DamagePredicate, ParseError> {
    model::parse_damage_predicate(v)
}

/// `LocationPredicate.CODEC` (`DistanceTrigger.start_position`).
pub fn parse_location_predicate_json(v: &Value) -> Result<LocationPredicate, ParseError> {
    model::parse_location_json(v)
}

/// `DistancePredicate.CODEC` (`nether_travel` / `fall_from_height` / `levitation`).
pub fn parse_distance_predicate_json(v: &Value) -> Result<DistancePredicate, ParseError> {
    model::parse_distance_predicate(v)
}

/// `EntityPredicate.CODEC` (the `DamagePredicate.source_entity` half).
pub fn parse_entity_predicate_json(v: &Value) -> Result<EntityPredicate, ParseError> {
    model::parse_entity_predicate(v)
}

/// `MobEffectsPredicate.CODEC` (the `effects_changed` `effects` map).
pub fn parse_mob_effects_json(v: &Value) -> Result<Vec<(String, EffectInstancePredicate)>, ParseError> {
    model::parse_mob_effects_json(v)
}

/// `StatePropertiesPredicate.CODEC` (`enter_block`'s `state` field).
pub fn parse_state_properties_json(v: &Value) -> Result<Vec<PropertyMatcher>, ParseError> {
    model::parse_state_properties_json(v)
}
