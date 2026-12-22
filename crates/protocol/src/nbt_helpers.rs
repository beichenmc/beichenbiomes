//! Network-form NBT helpers over `mc-nbt` (`NbtIo.readAnyTag/writeAnyTag`:
//! a single type byte + unnamed payload). The `End` type byte `0x00` has no
//! `Tag` variant in `mc-nbt`, so callers peek the lead byte: `0x00` encodes
//! "absent" for nullable-NBT slots.

use mc_nbt::{Compound, Tag};

use crate::DecodeError;

/// If the next byte is `0x00` (NBT End), consume it and return `true`.
pub fn consume_end(r: &mut &[u8]) -> bool {
    match r.first() {
        Some(0) => {
            *r = &r[1..];
            true
        }
        _ => false,
    }
}

/// Peek: is the next tag `End` (`0x00`)?
pub fn is_end(r: &[u8]) -> bool {
    matches!(r.first(), Some(0))
}

/// Read a network NBT tag that must be a compound (`ByteBufCodecs.
/// COMPOUND_TAG` / `FriendlyByteBuf.readNbt`). A leading `End` byte maps to
/// an empty compound; use `read_optional_compound` where null matters.
pub fn read_compound(r: &mut &[u8]) -> Result<Compound, DecodeError> {
    if consume_end(r) {
        return Ok(Compound::new());
    }
    match mc_nbt::read_network(r).map_err(|e| DecodeError::Nbt(format!("{e:?}")))? {
        Tag::Compound(c) => Ok(c),
        other => Err(DecodeError::BadNbtRoot {
            expected: "compound",
            found: format!("{other:?}"),
        }),
    }
}

/// Read a nullable compound: `End` byte -> `None`, compound -> `Some`.
/// (`FriendlyByteBuf.readNbt` returns null on End.)
pub fn read_optional_compound(r: &mut &[u8]) -> Result<Option<Compound>, DecodeError> {
    if consume_end(r) {
        return Ok(None);
    }
    match mc_nbt::read_network(r).map_err(|e| DecodeError::Nbt(format!("{e:?}")))? {
        Tag::Compound(c) => Ok(Some(c)),
        other => Err(DecodeError::BadNbtRoot {
            expected: "compound or end",
            found: format!("{other:?}"),
        }),
    }
}

/// Read a network NBT tag of any type (used by components whose network
/// codec falls back to their persistent codec —
/// `ByteBufCodecs.fromCodecWithRegistries`). Errors if the tag is `End`.
pub fn read_tag(r: &mut &[u8]) -> Result<Tag, DecodeError> {
    if is_end(r) {
        return Err(DecodeError::BadNbtRoot {
            expected: "non-end tag",
            found: "End".into(),
        });
    }
    mc_nbt::read_network(r).map_err(|e| DecodeError::Nbt(format!("{e:?}")))
}

/// Write a network NBT tag.
pub fn write_tag(tag: &Tag, out: &mut Vec<u8>) {
    let _ = mc_nbt::write_network(tag, out);
}

/// Write a compound as a network NBT tag.
pub fn write_compound(c: &Compound, out: &mut Vec<u8>) {
    let _ = mc_nbt::write_network(&Tag::Compound(c.clone()), out);
}

/// Write an optional compound (`None` = the `End` type byte `0x00`,
/// matching `writeNbt(null) -> writeAnyTag(EndTag)`).
pub fn write_optional_compound(c: &Option<Compound>, out: &mut Vec<u8>) {
    match c {
        Some(c) => write_compound(c, out),
        None => out.push(0),
    }
}
