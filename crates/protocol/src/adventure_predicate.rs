//! `AdventureModePredicate.STREAM_CODEC` (`AdventureModePredicate`) for the `can_break` and
//! `can_place_on` components, converted to and from the persistent NBT form the port keeps in
//! `DataComponent::AdventureModePredicate` (`AdventureModePredicate.CODEC`).
//!
//! Wire: `VarInt n | BlockPredicate*n` (`ByteBufCodecs.list()`), each `BlockPredicate` being
//! (`BlockPredicate`) `optional(holderSet(block)) | optional(StatePropertiesPredicate) |
//! optional(NbtPredicate) | DataComponentMatchers`.
//!
//! NBT: the compact list (`ExtraCodecs.compactListCodec`: one predicate bare, otherwise a list), each predicate a
//! compound `{blocks?, state?, nbt?}` (`HolderSetCodec`, `StatePropertiesPredicate.CODEC`, `NbtPredicate.CODEC`
//! = a lenient SNBT string).
//!
//! `DataComponentMatchers` (`components` and `predicates`, `DataComponentMatchers`) is not ported: it
//! needs the persistent component codecs and every `DataComponentPredicate` type. A wire predicate that carries
//! one is refused at decode, and an NBT predicate that carries one is left off the wire
//! ([`DataComponent::is_network_synced`](crate::item::DataComponent::is_network_synced)), so the server never
//! sends a predicate it cannot encode.

use mc_nbt::{Compound, List, Tag};

use crate::item::HolderSet;
use crate::nbt_helpers;
use crate::types::{read_utf8, write_utf8, Identifier, VarInt};
use crate::{Decode, DecodeError, Encode};

const BLOCK_REGISTRY: &str = "minecraft:block";
/// `ByteBufCodecs.STRING_UTF8` (`ByteBufCodecs`).
const MAX_STRING: usize = 32767;
const MAX_ENTRIES: i32 = 65536;

thread_local! {
    /// Open adventure-predicate decodes on this thread. An exact matcher holds typed components, and one of those
    /// can be a `can_break` again, so a hostile value nests at a few bytes per level.
    static ADVENTURE_NEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Nesting cap. A real predicate never nests (an exact matcher on a `can_break` inside a `can_break`); each level
/// costs several stack frames, so the cap is small.
const MAX_ADVENTURE_NEST: u32 = 4;

fn fail(message: &str) -> DecodeError {
    DecodeError::Other(message.to_string())
}

fn qualified(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

/// Wire form to the persistent NBT form.
///
/// A predicate with component matchers has no NBT form here. When only the exact list (`components`) is used it is
/// read in full and discarded, and the whole value is reported as [`DecodeError::SkippedComponent`]: the reader is
/// at the end of the value, so a caller may drop just this component and go on, even where the value has no length
/// prefix (a stack nested in a `container`). Partial matchers (`predicates`, sixteen codec types) are not parsed:
/// [`DecodeError::UnsupportedComponent`] leaves the reader mid-value, which only a length-delimited caller can skip.
pub(crate) fn decode(r: &mut &[u8]) -> Result<Tag, DecodeError> {
    // Past the cap the component is dropped (`UnsupportedComponent`: the caller skips it, or the delimited
    // outer component with it), not an error that disconnects the sender.
    let _nest = crate::NestGuard::enter(&ADVENTURE_NEST, MAX_ADVENTURE_NEST, "adventure predicate")
        .map_err(|_| DecodeError::UnsupportedComponent(-1))?;
    let count = VarInt::decode(r)?.0;
    // `AdventureModePredicate.CODEC` requires a non-empty list (`ExtraCodecs.nonEmptyList`), and the validated
    // stream codec re-encodes through it (`ItemStack`).
    if !(1..=MAX_ENTRIES).contains(&count) {
        return Err(DecodeError::InvalidLength { len: count, max: MAX_ENTRIES });
    }
    let mut predicates = Vec::with_capacity((count as usize).min(r.len()));
    let mut discarded = false;
    for _ in 0..count {
        let (predicate, had_matchers) = decode_predicate(r)?;
        discarded |= had_matchers;
        predicates.push(Tag::Compound(predicate));
    }
    if discarded {
        return Err(DecodeError::SkippedComponent(-1));
    }
    Ok(if predicates.len() == 1 {
        predicates.pop().expect("one predicate")
    } else {
        Tag::List(List::from_vec(predicates))
    })
}

/// One `BlockPredicate`; the flag is whether it carried exact component matchers (read and discarded).
fn decode_predicate(r: &mut &[u8]) -> Result<(Compound, bool), DecodeError> {
    let mut predicate = Compound::new();
    if bool::decode(r)? {
        predicate.insert("blocks", holder_set_to_nbt(&HolderSet::decode(r)?)?);
    }
    if bool::decode(r)? {
        predicate.insert("state", decode_state(r)?);
    }
    if bool::decode(r)? {
        let Tag::Compound(nbt) = nbt_helpers::read_tag(r)? else {
            return Err(fail("a block predicate's nbt must be a compound"));
        };
        predicate.insert("nbt", Tag::String(mc_nbt::snbt::to_snbt(&Tag::Compound(nbt))));
    }
    // `DataComponentMatchers.STREAM_CODEC`: the exact list (`DataComponentExactPredicate.STREAM_CODEC`, a list of
    // typed components), then the partial list.
    let exact = VarInt::decode(r)?.0;
    if !(0..=MAX_ENTRIES).contains(&exact) {
        return Err(DecodeError::InvalidLength { len: exact, max: MAX_ENTRIES });
    }
    for _ in 0..exact {
        let id = VarInt::decode(r)?.0;
        match crate::item::DataComponent::decode_typed(id, r) {
            Ok(crate::item::DataComponent::Opaque(_)) => {
                // A persistent-only component (`lock`, `container_loot`, ...) has no codec here: its fallback
                // swallowed the rest of the buffer, so this value cannot be read on. Drop the component.
                return Err(DecodeError::UnsupportedComponent(-1));
            }
            Ok(_) | Err(DecodeError::SkippedComponent(_)) => {}
            Err(e) => return Err(e),
        }
    }
    if VarInt::decode(r)?.0 != 0 {
        return Err(DecodeError::UnsupportedComponent(-1));
    }
    Ok((predicate, exact > 0))
}

/// `StatePropertiesPredicate.STREAM_CODEC` (`StatePropertiesPredicate`): a list of
/// `(name, Either<exact string, (optional min, optional max)>)`.
fn decode_state(r: &mut &[u8]) -> Result<Tag, DecodeError> {
    let count = VarInt::decode(r)?.0;
    if !(0..=MAX_ENTRIES).contains(&count) {
        return Err(DecodeError::InvalidLength { len: count, max: MAX_ENTRIES });
    }
    let mut state = Compound::new();
    for _ in 0..count {
        let name = read_utf8(r, MAX_STRING)?;
        let matcher = if bool::decode(r)? {
            Tag::String(read_utf8(r, MAX_STRING)?)
        } else {
            let mut range = Compound::new();
            if bool::decode(r)? {
                range.insert("min", Tag::String(read_utf8(r, MAX_STRING)?));
            }
            if bool::decode(r)? {
                range.insert("max", Tag::String(read_utf8(r, MAX_STRING)?));
            }
            Tag::Compound(range)
        };
        state.insert(name, matcher);
    }
    Ok(Tag::Compound(state))
}

/// `HolderSetCodec`: a named set is `"#namespace:tag"`; a direct set is a compact list of block names. An id no
/// block has is refused, so a client cannot make the server hold (and re-broadcast) an unknown block.
fn holder_set_to_nbt(set: &HolderSet) -> Result<Tag, DecodeError> {
    match set {
        HolderSet::NamedTag(tag) => Ok(Tag::String(format!("#{tag}"))),
        HolderSet::Direct(ids) => {
            let mut names = Vec::with_capacity(ids.len());
            for id in ids {
                let name = mc_data::registry::entry_name(BLOCK_REGISTRY, *id)
                    .ok_or_else(|| fail(&format!("unknown block registry id {id}")))?;
                names.push(Tag::String(name.to_string()));
            }
            Ok(if names.len() == 1 {
                names.pop().expect("one name")
            } else {
                Tag::List(List::from_vec(names))
            })
        }
    }
}

fn holder_set_from_nbt(tag: &Tag) -> Option<HolderSet> {
    match tag {
        Tag::String(s) => match s.strip_prefix('#') {
            Some(tag_name) => Some(HolderSet::NamedTag(tag_name.parse::<Identifier>().ok()?)),
            None => Some(HolderSet::Direct(vec![mc_data::registry::protocol_id(BLOCK_REGISTRY, &qualified(s))?])),
        },
        Tag::List(list) => {
            let mut ids = Vec::with_capacity(list.len());
            for entry in list.iter() {
                let Tag::String(name) = entry else { return None };
                ids.push(mc_data::registry::protocol_id(BLOCK_REGISTRY, &qualified(name))?);
            }
            Some(HolderSet::Direct(ids))
        }
        _ => None,
    }
}

/// Whether [`encode`] would write `tag`: the same checks without building the bytes, so a send that asks
/// per component whether it is network-synchronized does not encode it each time.
pub(crate) fn is_encodable(tag: &Tag) -> bool {
    fn state_ok(state: &Compound) -> bool {
        state.iter().all(|(_, matcher)| match matcher {
            Tag::String(_) => true,
            Tag::Compound(range) => range.iter().all(|(key, v)| matches!(key, "min" | "max") && matches!(v, Tag::String(_))),
            _ => false,
        })
    }
    fn entry_ok(predicate: &Compound) -> bool {
        predicate.iter().all(|(key, value)| match key {
            "blocks" => holder_set_from_nbt(value).is_some(),
            "state" => matches!(value, Tag::Compound(state) if state_ok(state)),
            "nbt" => match value {
                Tag::Compound(_) => true,
                Tag::String(s) => mc_nbt::snbt::parse_compound(s).is_ok(),
                _ => false,
            },
            _ => false,
        })
    }
    match tag {
        Tag::Compound(c) => entry_ok(c),
        Tag::List(list) if !list.is_empty() => list.iter().all(|e| matches!(e, Tag::Compound(c) if entry_ok(c))),
        _ => false,
    }
}

/// Append the wire form of `tag` to `out`; `false` (with `out` untouched) when the predicate cannot be written:
/// it is not the NBT form of an `AdventureModePredicate`, names an unknown block, or carries component matchers.
pub(crate) fn encode(tag: &Tag, out: &mut Vec<u8>) -> bool {
    let entries: Vec<&Compound> = match tag {
        Tag::Compound(c) => vec![c],
        Tag::List(list) if !list.is_empty() => {
            let mut v = Vec::with_capacity(list.len());
            for entry in list.iter() {
                let Tag::Compound(c) = entry else { return false };
                v.push(c);
            }
            v
        }
        _ => return false,
    };
    let mut buf = Vec::new();
    VarInt(entries.len() as i32).encode(&mut buf);
    for predicate in entries {
        if !encode_predicate(predicate, &mut buf) {
            return false;
        }
    }
    out.extend_from_slice(&buf);
    true
}

fn encode_predicate(predicate: &Compound, out: &mut Vec<u8>) -> bool {
    if predicate.iter().any(|(key, _)| !matches!(key, "blocks" | "state" | "nbt")) {
        return false;
    }
    match predicate.get("blocks") {
        None => false.encode(out),
        Some(tag) => {
            let Some(set) = holder_set_from_nbt(tag) else { return false };
            true.encode(out);
            set.encode(out);
        }
    }
    match predicate.get("state") {
        None => false.encode(out),
        Some(Tag::Compound(state)) => {
            true.encode(out);
            if !encode_state(state, out) {
                return false;
            }
        }
        Some(_) => return false,
    }
    match predicate.get("nbt") {
        None => false.encode(out),
        Some(tag) => {
            let compound = match tag {
                Tag::Compound(c) => c.clone(),
                Tag::String(s) => match mc_nbt::snbt::parse_compound(s) {
                    Ok(c) => c,
                    Err(_) => return false,
                },
                _ => return false,
            };
            true.encode(out);
            nbt_helpers::write_compound(&compound, out);
        }
    }
    // No component matchers: the exact list and the partial list are both empty.
    VarInt(0).encode(out);
    VarInt(0).encode(out);
    true
}

fn encode_state(state: &Compound, out: &mut Vec<u8>) -> bool {
    VarInt(state.iter().count() as i32).encode(out);
    for (name, matcher) in state.iter() {
        write_utf8(out, name, MAX_STRING);
        match matcher {
            Tag::String(value) => {
                true.encode(out);
                write_utf8(out, value, MAX_STRING);
            }
            Tag::Compound(range) => {
                if range.iter().any(|(key, _)| !matches!(key, "min" | "max")) {
                    return false;
                }
                false.encode(out);
                for key in ["min", "max"] {
                    match range.get(key) {
                        None => false.encode(out),
                        Some(Tag::String(value)) => {
                            true.encode(out);
                            write_utf8(out, value, MAX_STRING);
                        }
                        Some(_) => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(snbt: &str) -> Tag {
        let tag = mc_nbt::snbt::parse(snbt).expect("snbt");
        let mut wire = Vec::new();
        assert!(encode(&tag, &mut wire), "{snbt} must encode");
        let mut r = wire.as_slice();
        let back = decode(&mut r).expect("decodes");
        assert!(r.is_empty(), "{snbt} left bytes");
        back
    }

    #[test]
    fn a_single_block_predicate_round_trips_bare() {
        let tag = roundtrip("{blocks:\"minecraft:stone\"}");
        assert_eq!(tag, mc_nbt::snbt::parse("{blocks:\"minecraft:stone\"}").unwrap());
    }

    #[test]
    fn several_predicates_with_tags_state_and_nbt_round_trip() {
        let snbt = "[{blocks:\"#minecraft:logs\"},\
                    {blocks:[\"minecraft:oak_door\",\"minecraft:birch_door\"],state:{half:\"lower\",facing:{min:\"north\",max:\"south\"}},nbt:\"{x:1}\"}]";
        let back = roundtrip(snbt);
        let Tag::List(list) = &back else { panic!("two predicates are a list") };
        assert_eq!(list.len(), 2);
        let second = list.get_compound(1).expect("second predicate");
        assert!(second.get_compound("state").is_some_and(|s| s.get_str("half") == Some("lower")));
        assert_eq!(second.get_str("nbt").map(|s| mc_nbt::snbt::parse_compound(s).is_ok()), Some(true));
    }

    #[test]
    fn component_matchers_are_refused_on_decode_and_left_off_the_wire() {
        let mut wire = Vec::new();
        assert!(!encode(&mc_nbt::snbt::parse("{blocks:\"minecraft:stone\",components:{}}").unwrap(), &mut wire));
        assert!(wire.is_empty(), "a refused predicate writes nothing");
        // One predicate with a non-empty exact list.
        let bytes = [1u8, 0, 0, 0, 1];
        assert!(decode(&mut &bytes[..]).is_err());
    }

    #[test]
    fn an_unknown_block_id_is_refused() {
        // One predicate, blocks present as a direct set of one unknown id.
        let bytes = [1u8, 1, 2, 0xff, 0x7f, 0, 0, 0, 0, 0];
        assert!(decode(&mut &bytes[..]).is_err());
    }

    #[test]
    fn an_empty_list_is_refused() {
        assert!(decode(&mut &[0u8][..]).is_err());
    }
}
