//! `NbtUtils.compareNbt(expected, actual, partialListMatches = true)` (`NbtUtils`):
//! the partial match `/execute if data`, `@e[nbt=…]`, item predicates and the NBT path pattern
//! filters use.

use crate::Tag;

/// Whether `actual` contains everything `expected` names. Compounds match on a subset of keys,
/// and lists match when every expected element finds some actual element that contains it.
pub fn compare_nbt(expected: &Tag, actual: Option<&Tag>) -> bool {
    let Some(actual) = actual else { return false };
    if expected.id() != actual.id() {
        return false;
    }
    match (expected, actual) {
        (Tag::Compound(e), Tag::Compound(a)) => {
            a.len() >= e.len() && e.iter().all(|(k, v)| compare_nbt(v, a.get(k)))
        }
        (Tag::List(e), Tag::List(a)) => {
            if e.0.is_empty() {
                return a.0.is_empty();
            }
            a.0.len() >= e.0.len() && e.0.iter().all(|t| a.0.iter().any(|v| compare_nbt(t, Some(v))))
        }
        _ => expected == actual,
    }
}
