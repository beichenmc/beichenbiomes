//! Big-endian binary NBT codec — port of `net.minecraft.nbt.NbtIo` +
//! the per-tag `TagType` loaders.
//!
//! Two wire forms exist:
//! - **File form** ([`read_named`]/[`write_named`]): `u8 type_id`,
//!   MUTF-8 name, payload. Vanilla writes an *empty* root name
//!   (`NbtIo.writeUnnamedTag` writes `writeUTF("")`), so round-tripping through
//!   vanilla loses the name — we preserve whatever name we were given.
//! - **Network form** ([`read_network`]/[`write_network`]): `u8 type_id` +
//!   payload, no name (`NbtIo.readAnyTag`/`writeAnyTag`, as used by
//!   `FriendlyByteBuf.readNbt`). A lone `0x00` decodes to [`Tag::End`].
//!
//! Accounting mirrors `NbtAccounter` (`NbtAccounter`):
//! a byte quota plus a 512-deep recursion cap pushed by `ListTag`/`CompoundTag`
//! loads only. The accounting constants below are the same heap-estimate values
//! vanilla uses (`SELF_SIZE_IN_BYTES`), not actual wire bytes.

use crate::mutf8;
use crate::{Compound, List, Tag};
use std::io::Read;
use thiserror::Error;

/// Any codec failure. `Io` covers decompression failures; the rest are format
/// violations or accounter limits (`NbtAccounterException` → `Accounter`).
#[derive(Debug, Error)]
pub enum Error {
    #[error("unexpected end of NBT stream")]
    UnexpectedEof,
    #[error("invalid tag id {0} (must be 0..=12)")]
    InvalidTagId(u8),
    #[error("invalid MUTF-8 string at byte offset {offset}")]
    InvalidMutf8 { offset: usize },
    #[error("MUTF-8 string too long ({utf16_len} UTF-16 units, max 65535 encoded bytes)")]
    StringTooLong { utf16_len: usize },
    #[error("root tag must be a named compound tag")]
    RootNotCompound,
    #[error("missing element type on non-empty TAG_List")]
    ListMissingType,
    #[error("TAG_List length cannot be negative: {0}")]
    NegativeListLength(i32),
    #[error("array tag length cannot be negative: {0}")]
    NegativeArrayLength(i32),
    #[error("NBT data exceeds allowed quota: tried to account {attempted} bytes (used {used}, max {max})")]
    QuotaExceeded { attempted: u64, used: u64, max: u64 },
    #[error("NBT tag nesting too deep (depth > {0})")]
    DepthExceeded(u32),
    #[error("decompression failed: {0}")]
    Inflate(std::io::Error),
    #[error("SNBT parse error: {0}")]
    Snbt(#[from] crate::snbt::SnbtError),
}

/// Port of `net.minecraft.nbt.NbtAccounter`: counts "accounted" bytes (vanilla
/// heap-size estimates, not wire bytes) against a quota, plus a recursion-depth
/// cap. Vanilla defaults: `defaultQuota()` = 2 MiB for the network codec
/// (`FriendlyByteBuf.readNbt`), `uncompressedQuota()` = 100 MiB for compressed
/// file reads, `unlimitedHeap()` for plain file reads.
#[derive(Debug, Clone)]
pub struct Accounter {
    quota: u64,
    usage: u64,
    max_depth: u32,
    depth: u32,
}

impl Accounter {
    /// `NbtAccounter.DEFAULT_NBT_QUOTA` — the network quota.
    pub const DEFAULT_QUOTA: u64 = 2 * 1024 * 1024;
    /// `NbtAccounter.UNCOMPRESSED_NBT_QUOTA` — used for gzip/zlib file input.
    pub const UNCOMPRESSED_QUOTA: u64 = 100 * 1024 * 1024;
    /// `NbtAccounter.MAX_STACK_DEPTH` (`NbtAccounter`):
    /// the depth cap for network and on-disk NBT alike. Decode threads run with
    /// `crate::DECODE_THREAD_STACK`, which holds 512 levels.
    pub const MAX_DEPTH: u32 = 512;

    pub fn new(quota: u64) -> Self {
        Self::with_depth(quota, Self::MAX_DEPTH)
    }

    pub fn with_depth(quota: u64, max_depth: u32) -> Self {
        Accounter { quota, usage: 0, max_depth, depth: 0 }
    }

    pub fn default_quota() -> Self {
        Self::new(Self::DEFAULT_QUOTA)
    }

    pub fn uncompressed_quota() -> Self {
        Self::new(Self::UNCOMPRESSED_QUOTA)
    }

    pub fn unlimited() -> Self {
        Self::new(u64::MAX)
    }

    /// `accountBytes(size)` — fails if `usage + size` exceeds the quota.
    #[inline]
    pub fn account(&mut self, size: u64) -> Result<(), Error> {
        if self.usage.saturating_add(size) > self.quota {
            return Err(Error::QuotaExceeded {
                attempted: size,
                used: self.usage,
                max: self.quota,
            });
        }
        self.usage += size;
        Ok(())
    }

    /// `accountBytes(bytesPerEntry, count)` = `accountBytes(per * count)`
    /// (vanilla multiplies as `long`; saturating is equivalent for quotas).
    #[inline]
    pub fn account_each(&mut self, bytes_per_entry: u64, count: u64) -> Result<(), Error> {
        self.account(bytes_per_entry.saturating_mul(count))
    }

    /// `pushDepth` — called by ListTag/CompoundTag loads only.
    #[inline]
    pub fn push_depth(&mut self) -> Result<(), Error> {
        if self.depth >= self.max_depth {
            return Err(Error::DepthExceeded(self.max_depth));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    pub fn pop_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Vanilla `getUsage` — accounted (not wire) bytes consumed so far.
    pub fn usage(&self) -> u64 {
        self.usage
    }
}

/// Bounds-checked big-endian cursor over `&[u8]`. Reading consumes; the slice
/// passed to `&mut &[u8]` APIs advances past what was read.
struct Reader<'a> {
    cur: &'a [u8],
    off: usize, // absolute offset in the original slice (for error reporting)
}

impl<'a> Reader<'a> {
    #[inline]
    fn new(cur: &'a [u8]) -> Self {
        Reader { cur, off: 0 }
    }

    #[inline]
    fn byte(&mut self) -> Result<u8, Error> {
        let (b, rest) = self.cur.split_first().ok_or(Error::UnexpectedEof)?;
        self.cur = rest;
        self.off += 1;
        Ok(*b)
    }

    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.cur.len() < n {
            return Err(Error::UnexpectedEof);
        }
        let (head, tail) = self.cur.split_at(n);
        self.cur = tail;
        self.off += n;
        Ok(head)
    }

    #[inline]
    fn i16(&mut self) -> Result<i16, Error> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    #[inline]
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    #[inline]
    fn i32(&mut self) -> Result<i32, Error> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    #[inline]
    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    #[inline]
    fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    #[inline]
    fn f64(&mut self) -> Result<f64, Error> {
        Ok(f64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// `DataInput.readUTF`: `u16` byte length + MUTF-8 payload.
    #[inline]
    fn utf(&mut self) -> Result<String, Error> {
        let len = self.u16()? as usize;
        mutf8::decode(self.take(len)?)
    }
}

#[inline]
fn utf16_len(s: &str) -> u64 {
    if s.is_ascii() {
        s.len() as u64
    } else {
        s.encode_utf16().count() as u64
    }
}

#[inline]
fn decode_bytes_i8(raw: &[u8]) -> Vec<i8> {
    let mut out = Vec::<i8>::with_capacity(raw.len());
    // SAFETY: `i8` and `u8` have identical layout and all bit patterns are valid.
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), out.as_mut_ptr().cast::<u8>(), raw.len());
        out.set_len(raw.len());
    }
    out
}

#[inline]
fn decode_be_ints(raw: &[u8], count: usize) -> Vec<i32> {
    debug_assert_eq!(raw.len(), count * 4);
    let mut out = Vec::<i32>::with_capacity(count);
    // SAFETY: `out` has capacity for `count` `i32`s (`count * 4` bytes) and
    // `raw` has exact byte length `count * 4`; `i32` has no invalid bit patterns.
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), out.as_mut_ptr().cast::<u8>(), count * 4);
        out.set_len(count);
    }
    #[cfg(target_endian = "little")]
    for x in &mut out {
        *x = i32::from_be(*x);
    }
    out
}

#[inline]
fn decode_be_longs(raw: &[u8], count: usize) -> Vec<i64> {
    debug_assert_eq!(raw.len(), count * 8);
    let mut out = Vec::<i64>::with_capacity(count);
    // SAFETY: `out` has capacity for `count` `i64`s (`count * 8` bytes) and
    // `raw` has exact byte length `count * 8`; `i64` has no invalid bit patterns.
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), out.as_mut_ptr().cast::<u8>(), count * 8);
        out.set_len(count);
    }
    #[cfg(target_endian = "little")]
    for x in &mut out {
        *x = i64::from_be(*x);
    }
    out
}

#[inline]
fn write_be_ints(v: &[i32], out: &mut Vec<u8>) {
    out.reserve(4 + v.len() * 4);
    out.extend_from_slice(&(v.len() as i32).to_be_bytes());
    if v.is_empty() {
        return;
    }
    let start = out.len();
    // SAFETY: `reserve(v.len() * 4)` guarantees capacity; writing `v.len()`
    // unaligned big-endian `i32`s initializes `v.len() * 4` bytes.
    unsafe {
        let dst = out.as_mut_ptr().add(start).cast::<i32>();
        for (i, &n) in v.iter().enumerate() {
            dst.add(i).write_unaligned(n.to_be());
        }
        out.set_len(start + v.len() * 4);
    }
}

#[inline]
fn write_be_longs(v: &[i64], out: &mut Vec<u8>) {
    out.reserve(4 + v.len() * 8);
    out.extend_from_slice(&(v.len() as i32).to_be_bytes());
    if v.is_empty() {
        return;
    }
    let start = out.len();
    // SAFETY: `reserve(v.len() * 8)` guarantees capacity; writing `v.len()`
    // unaligned big-endian `i64`s initializes `v.len() * 8` bytes.
    unsafe {
        let dst = out.as_mut_ptr().add(start).cast::<i64>();
        for (i, &n) in v.iter().enumerate() {
            dst.add(i).write_unaligned(n.to_be());
        }
        out.set_len(start + v.len() * 8);
    }
}

/// Read one tag payload of the given type id (`type.load(input, accounter)`).
/// `type_id` 0 never reaches here (callers handle End).
fn read_payload(r: &mut Reader<'_>, acc: &mut Accounter, type_id: u8) -> Result<Tag, Error> {
    Ok(match type_id {
        // SELF_SIZE_IN_BYTES constants from each vanilla tag class.
        1 => {
            acc.account(9)?;
            Tag::Byte(r.byte()? as i8)
        }
        2 => {
            acc.account(10)?;
            Tag::Short(r.i16()?)
        }
        3 => {
            acc.account(12)?;
            Tag::Int(r.i32()?)
        }
        4 => {
            acc.account(16)?;
            Tag::Long(r.i64()?)
        }
        5 => {
            acc.account(12)?;
            Tag::Float(r.f32()?)
        }
        6 => {
            acc.account(16)?;
            Tag::Double(r.f64()?)
        }
        7 => {
            acc.account(24)?;
            let len = r.i32()?;
            if len < 0 {
                return Err(Error::NegativeArrayLength(len));
            }
            let len = len as usize;
            acc.account_each(1, len as u64)?;
            if len > r.cur.len() {
                return Err(Error::UnexpectedEof);
            }
            let raw = r.take(len)?;
            Tag::ByteArray(decode_bytes_i8(raw))
        }
        8 => {
            acc.account(36)?;
            let s = r.utf()?;
            acc.account_each(2, utf16_len(&s))?; // 2 * string.length()
            Tag::String(s)
        }
        9 => read_list(r, acc)?,
        10 => read_compound(r, acc)?,
        11 => {
            acc.account(24)?;
            let len = r.i32()?;
            if len < 0 {
                return Err(Error::NegativeArrayLength(len));
            }
            let len = len as usize;
            acc.account_each(4, len as u64)?;
            // One pass over a byte slice instead of per-element reads.
            if len > r.cur.len() / 4 {
                return Err(Error::UnexpectedEof);
            }
            let raw = r.take(len * 4)?;
            Tag::IntArray(decode_be_ints(raw, len))
        }
        12 => {
            acc.account(24)?;
            let len = r.i32()?;
            if len < 0 {
                return Err(Error::NegativeArrayLength(len));
            }
            let len = len as usize;
            acc.account_each(8, len as u64)?;
            if len > r.cur.len() / 8 {
                return Err(Error::UnexpectedEof);
            }
            let raw = r.take(len * 8)?;
            Tag::LongArray(decode_be_longs(raw, len))
        }
        other => return Err(Error::InvalidTagId(other)),
    })
}

/// `ListTag.TYPE.load` — pushes depth, reads element type + count, then loads
/// elements and applies `addAndUnwrap` (strips `{"": v}` wrapper compounds).
fn read_list(r: &mut Reader<'_>, acc: &mut Accounter) -> Result<Tag, Error> {
    acc.push_depth()?;
    let result = (|| {
        acc.account(36)?;
        let element_id = r.byte()?;
        let count = r.i32()?;
        if count < 0 {
            return Err(Error::NegativeListLength(count));
        }
        if element_id == 0 && count > 0 {
            // `NbtFormatException("Missing type on ListTag")`
            return Err(Error::ListMissingType);
        }
        let count = count as usize;
        acc.account_each(4, count as u64)?;
        if count == 0 {
            return Ok(Tag::List(List(Vec::new())));
        }
        let mut items = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let tag = read_payload(r, acc, element_id)?;
            // ListTag.addAndUnwrap → tryUnwrap: a compound holding only the
            // empty key is the heterogeneous-list wrapper.
            let tag = match tag {
                Tag::Compound(mut c) if c.len() == 1 && c.contains_key("") => {
                    match c.remove("") {
                        Some(v) => v,
                        None => Tag::Compound(c),
                    }
                }
                other => other,
            };
            items.push(tag);
        }
        Ok(Tag::List(List(items)))
    })();
    acc.pop_depth();
    result
}

/// `CompoundTag.TYPE.load` — pushes depth, reads `id+name+payload` entries
/// until an `End` (0) entry id.
fn read_compound(r: &mut Reader<'_>, acc: &mut Accounter) -> Result<Tag, Error> {
    acc.push_depth()?;
    let result = (|| {
        acc.account(48)?;
        let mut map = Compound::new();
        loop {
            let entry_id = r.byte()?;
            if entry_id == 0 {
                break;
            }
            if entry_id > 12 {
                return Err(Error::InvalidTagId(entry_id));
            }
            // CompoundTag.readString: readUTF + 28 + 2*len accounting.
            let key = r.utf()?;
            acc.account(28)?;
            acc.account_each(2, utf16_len(&key))?;
            let value = read_payload(r, acc, entry_id)?;
            if map.insert(key, value).is_none() {
                acc.account(36)?; // charged only for new keys (Map::put == null)
            }
        }
        Ok(Tag::Compound(map))
    })();
    acc.pop_depth();
    result
}

// Match Reader::utf for non-ASCII encodings (including alternate encodings
// of ASCII names), without allocating a String for the common ASCII case.
fn visit_utf<T>(r: &mut Reader<'_>, visit: impl FnOnce(&[u8]) -> T) -> Result<T, Error> {
    let len = r.u16()? as usize;
    let bytes = r.take(len)?;
    if mutf8::is_plain_mutf8_ascii(bytes) {
        Ok(visit(bytes))
    } else {
        Ok(visit(mutf8::decode(bytes)?.as_bytes()))
    }
}

fn skip_payload(r: &mut Reader<'_>, acc: &mut Accounter, id: u8) -> Result<(), Error> {
    const WIDTH: [usize; 7] = [0, 1, 2, 4, 8, 4, 8];

    match id {
        1..=6 => { r.take(WIDTH[id as usize])?; }
        7 | 11 | 12 => {
            let n = r.i32()?;
            let n = usize::try_from(n).map_err(|_| Error::NegativeArrayLength(n))?;
            let width = match id { 7 => 1, 11 => 4, _ => 8 };
            r.take(n.checked_mul(width).ok_or(Error::UnexpectedEof)?)?;
        }
        8 => visit_utf(r, |_| ())?,
        9 => {
            acc.push_depth()?;
            let res = (|| -> Result<(), Error> {
                let element = r.byte()?;
                let n = r.i32()?;
                let n = usize::try_from(n).map_err(|_| Error::NegativeListLength(n))?;
                if n != 0 {
                    match element {
                        0 => return Err(Error::ListMissingType),
                        1..=6 => {
                            let len = n.checked_mul(WIDTH[element as usize]).ok_or(Error::UnexpectedEof)?;
                            r.take(len)?;
                        }
                        _ => {
                            for _ in 0..n {
                                skip_payload(r, acc, element)?;
                            }
                        }
                    }
                }
                Ok(())
            })();
            acc.pop_depth();
            res?;
        }
        10 => {
            acc.push_depth()?;
            let res = (|| -> Result<(), Error> {
                loop {
                    let entry = r.byte()?;
                    if entry == 0 {
                        break;
                    }
                    if entry > 12 {
                        return Err(Error::InvalidTagId(entry));
                    }
                    visit_utf(r, |_| ())?;
                    skip_payload(r, acc, entry)?;
                }
                Ok(())
            })();
            acc.pop_depth();
            res?;
        }
        _ => return Err(Error::InvalidTagId(id)),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// File form: read `id + MUTF-8 name + payload`; root must be a compound.
/// (`NbtIo.read(DataInput)` → `readUnnamedTag` + compound check.)
///
/// Consumes exactly the NBT bytes; trailing bytes (if any) are left unread when
/// `data` is advanced — see [`read_named_from`].
pub fn read_named(data: &[u8]) -> Result<(String, Compound), Error> {
    let mut slice = data;
    let (name, tag) = read_named_from(&mut slice)?;
    match tag {
        Tag::Compound(c) => Ok((name, c)),
        // Includes Tag::End (type id 0): NbtIo.read throws
        // "Root tag must be a named compound tag".
        _ => Err(Error::RootNotCompound),
    }
}

/// Read distinct named root fields, in the order requested. Unselected
/// payloads are validated and skipped without building their tag trees.
/// Like [`read_named`], this uses the on-disk depth limit, no heap quota,
/// and the final value when an input compound repeats a key.
pub fn read_named_fields<const N: usize>(
    data: &[u8],
    fields: [&str; N],
) -> Result<[Option<Tag>; N], Error> {
    let mut r = Reader::new(data);
    if r.byte()? != crate::tag_id::COMPOUND {
        return Err(Error::RootNotCompound);
    }
    visit_utf(&mut r, |_| ())?;
    let mut acc = Accounter::unlimited();
    acc.push_depth()?;
    let mut values = std::array::from_fn(|_| None);
    loop {
        let id = r.byte()?;
        if id == 0 {
            return Ok(values);
        }
        if id > 12 {
            return Err(Error::InvalidTagId(id));
        }
        let index = visit_utf(&mut r, |key| fields.iter().position(|f| f.as_bytes() == key))?;
        if let Some(i) = index {
            values[i] = Some(read_payload(&mut r, &mut acc, id)?);
        } else {
            skip_payload(&mut r, &mut acc, id)?;
        }
    }
}

/// Like [`read_named`] but advances `data` past the consumed bytes and returns
/// the raw root tag (which may be non-compound). Uses `Accounter::unlimited()`,
/// matching `NbtIo.read(DataInput)`.
pub fn read_named_from(data: &mut &[u8]) -> Result<(String, Tag), Error> {
    read_named_with(data, &mut Accounter::unlimited())
}

/// File form with an explicit accounter.
pub fn read_named_with(data: &mut &[u8], acc: &mut Accounter) -> Result<(String, Tag), Error> {
    let mut r = Reader::new(data);
    let type_id = r.byte()?;
    let (name, tag) = if type_id == 0 {
        // readUnnamedTag returns EndTag without reading a name.
        (String::new(), Tag::End)
    } else {
        if type_id > 12 {
            return Err(Error::InvalidTagId(type_id));
        }
        let name = r.utf()?;
        let tag = read_payload(&mut r, acc, type_id)?;
        (name, tag)
    };
    *data = r.cur;
    Ok((name, tag))
}

/// File form write: `id + name + payload` for a root compound
/// (`NbtIo.write`/`CompoundTag.writeNamedTag`). To match vanilla byte-for-byte
/// pass an empty `name` (vanilla always writes `""`).
pub fn write_named(name: &str, tag: &Compound, out: &mut Vec<u8>) -> Result<(), Error> {
    out.push(crate::tag_id::COMPOUND);
    mutf8::write_utf(out, name)?;
    write_compound(tag, out)?;
    Ok(())
}

/// Network form read (`NbtIo.readAnyTag`): `id + payload`, no name. Uses
/// `Accounter::default_quota()` (2 MiB, 512 depth) like `FriendlyByteBuf.readNbt`.
/// Returns [`Tag::End`] for a lone `0x00` byte (vanilla's null NBT).
pub fn read_network(data: &mut &[u8]) -> Result<Tag, Error> {
    read_network_limited(data, &mut Accounter::default_quota())
}

/// Network form read with an explicit accounter — for sharing a quota across
/// multiple tags in one packet field, or enforcing tighter limits.
pub fn read_network_limited(data: &mut &[u8], acc: &mut Accounter) -> Result<Tag, Error> {
    let mut r = Reader::new(data);
    let type_id = r.byte()?;
    let tag = if type_id == 0 {
        Tag::End
    } else {
        read_payload(&mut r, acc, type_id)?
    };
    *data = r.cur;
    Ok(tag)
}

/// Network form write (`NbtIo.writeAnyTag`): `id + payload`; `Tag::End` writes
/// a single `0x00`. Errors only on MUTF-8 strings exceeding the 65535-byte
/// `writeUTF` limit.
pub fn write_network(tag: &Tag, out: &mut Vec<u8>) -> Result<(), Error> {
    out.push(tag.id());
    if tag.id() != 0 {
        write_payload(tag, out)?;
    }
    Ok(())
}

fn write_payload(tag: &Tag, out: &mut Vec<u8>) -> Result<(), Error> {
    match tag {
        Tag::End => {}
        Tag::Byte(v) => out.push(*v as u8),
        Tag::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Float(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Double(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::ByteArray(v) => {
            out.reserve(4 + v.len());
            out.extend_from_slice(&(v.len() as i32).to_be_bytes());
            // SAFETY: `i8` and `u8` have identical layout.
            let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), v.len()) };
            out.extend_from_slice(bytes);
        }
        Tag::String(s) => mutf8::write_utf(out, s)?,
        Tag::List(list) => write_list(list, out)?,
        Tag::Compound(c) => write_compound(c, out)?,
        Tag::IntArray(v) => write_be_ints(v, out),
        Tag::LongArray(v) => write_be_longs(v, out),
    }
    Ok(())
}

/// `ListTag.write`: emit the homogeneous element id if all elements share one,
/// else `COMPOUND` (10) with non-compound elements wrapped as `{"": <el>}` and
/// already-wrapped `{"": v}` compounds double-wrapped
/// (`identifyRawElementType`/`wrapIfNeeded`).
fn write_list(list: &List, out: &mut Vec<u8>) -> Result<(), Error> {
    let mut element_id = 0u8;
    for el in &list.0 {
        let id = el.id();
        if element_id == 0 {
            element_id = id;
        } else if element_id != id {
            element_id = crate::tag_id::COMPOUND;
            break;
        }
    }
    out.push(element_id);
    out.extend_from_slice(&(list.0.len() as i32).to_be_bytes());
    for el in &list.0 {
        if element_id != crate::tag_id::COMPOUND {
            write_payload(el, out)?;
        } else {
            // wrapIfNeeded: real compounds (unless they are wrappers) pass
            // through; everything else gets the {"": v} wrapper.
            let wrapped_owned;
            let el_ref = match el {
                Tag::Compound(c) if !(c.len() == 1 && c.contains_key("")) => el,
                other => {
                    let mut w = Compound::new();
                    w.insert("", other.clone());
                    wrapped_owned = Tag::Compound(w);
                    &wrapped_owned
                }
            };
            write_payload(el_ref, out)?;
        }
    }
    Ok(())
}

/// Write a single tag payload without its leading type id or name.
/// Useful for streaming encoders that emit outer compound framing directly.
#[inline]
pub fn write_tag_payload(tag: &Tag, out: &mut Vec<u8>) -> Result<(), Error> {
    write_payload(tag, out)
}

/// `CompoundTag.write`: `id + name + payload` per entry, then a `0` terminator.
/// `Tag::End` entries write just their id byte (0), which effectively ends the
/// compound early — matching vanilla exactly.
fn write_compound(c: &Compound, out: &mut Vec<u8>) -> Result<(), Error> {
    for (key, tag) in c.iter() {
        out.push(tag.id());
        if tag.id() != 0 {
            mutf8::write_utf(out, key)?;
            write_payload(tag, out)?;
        }
    }
    out.push(0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Compressed helpers — level.dat (gzip), region chunks (zlib)
// ---------------------------------------------------------------------------

/// Read a gzip-compressed named-root NBT document (`NbtIo.readCompressed`,
/// used for `level.dat`/`*.dat` files). Applies `UNCOMPRESSED_QUOTA` (100 MiB)
/// on the decompressed stream like vanilla file reads.
pub fn read_gzip_named(data: &[u8]) -> Result<(String, Compound), Error> {
    read_flated(data, Flate::Gzip)
}

/// Read a zlib-compressed named-root NBT document — the `compression=2`
/// (deflate) form of Anvil region chunk data.
pub fn read_zlib_named(data: &[u8]) -> Result<(String, Compound), Error> {
    read_flated(data, Flate::Zlib)
}

/// Read a gzip-compressed document with an explicit accounter.
pub fn read_gzip_named_with(data: &[u8], acc: &mut Accounter) -> Result<(String, Compound), Error> {
    read_flated_with(data, Flate::Gzip, acc)
}

/// Read a zlib-compressed document with an explicit accounter.
pub fn read_zlib_named_with(data: &[u8], acc: &mut Accounter) -> Result<(String, Compound), Error> {
    read_flated_with(data, Flate::Zlib, acc)
}

enum Flate {
    Gzip,
    Zlib,
}

fn read_flated(data: &[u8], which: Flate) -> Result<(String, Compound), Error> {
    read_flated_with(data, which, &mut Accounter::uncompressed_quota())
}

fn read_flated_with(data: &[u8], which: Flate, acc: &mut Accounter) -> Result<(String, Compound), Error> {
    use flate2::read::{GzDecoder, ZlibDecoder};
    let mut buf = Vec::new();
    match which {
        // read_to_end bound: stop at quota bytes so a malicious input can't
        // decompress into unbounded memory before accounting kicks in.
        Flate::Gzip => GzDecoder::new(data)
            .take(acc.quota.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(Error::Inflate)?,
        Flate::Zlib => ZlibDecoder::new(data)
            .take(acc.quota.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(Error::Inflate)?,
    };
    let mut slice = buf.as_slice();
    let (name, tag) = read_named_with(&mut slice, acc)?;
    match tag {
        Tag::Compound(c) => Ok((name, c)),
        _ => Err(Error::RootNotCompound),
    }
}

/// gzip-compress a named document (`NbtIo.writeCompressed`). Default
/// compression level; mtime-free output from zlib-rs keeps bytes deterministic.
pub fn write_gzip_named(name: &str, tag: &Compound) -> Result<Vec<u8>, Error> {
    write_flated(name, tag, Flate::Gzip)
}

/// zlib-compress a named document (region chunk `compression=2` form).
pub fn write_zlib_named(name: &str, tag: &Compound) -> Result<Vec<u8>, Error> {
    write_flated(name, tag, Flate::Zlib)
}

fn write_flated(name: &str, tag: &Compound, which: Flate) -> Result<Vec<u8>, Error> {
    use flate2::write::{GzEncoder, ZlibEncoder};
    use flate2::Compression;
    use std::io::Write;

    let mut raw = Vec::new();
    write_named(name, tag, &mut raw)?;
    match which {
        Flate::Gzip => {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).map_err(Error::Inflate)?;
            enc.finish().map_err(Error::Inflate)
        }
        Flate::Zlib => {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).map_err(Error::Inflate)?;
            enc.finish().map_err(Error::Inflate)
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming cursor — DOM-free reads for hot paths (region chunk decode)
// ---------------------------------------------------------------------------

/// Bounds-checked cursor over an already-decompressed NBT document, for
/// readers that decode straight into their own structures instead of
/// materializing a [`Tag`] DOM.
///
/// The byte-level semantics are identical to the DOM reader above: the same
/// big-endian primitives, the same MUTF-8 names/strings (`visit_utf`), the
/// same `0..=12` tag-id validation, negative-length rejection, the same
/// `Accounter::unlimited()` depth cap (512, `NbtAccounter.MAX_STACK_DEPTH`),
/// and the same trailing-bytes tolerance. The heap-quota counters are not
/// advanced (they estimate DOM heap, which a streaming reader does not
/// build); the depth cap is enforced.
///
/// File form: [`Cursor::begin_root`] validates the root id and name, then
/// entries are iterated with [`Cursor::next_key`] until it returns `None`
/// (the `End` byte), one [`Cursor::compound_end`] to pop the depth level.
/// Nested compounds use the same `compound_begin`/`next_key`/`compound_end`
/// triple, lists `list_begin`/`list_end`.
pub struct Cursor<'a> {
    r: Reader<'a>,
    orig: &'a [u8],
    acc: Accounter,
}

impl<'a> Cursor<'a> {
    /// Start a cursor over file-form bytes (`id + name + payload`).
    pub fn new(data: &'a [u8]) -> Self {
        Cursor {
            r: Reader::new(data),
            orig: data,
            acc: Accounter::unlimited(),
        }
    }

    /// `NbtIo.read` root step: the root tag id (must be `COMPOUND` or
    /// [`Error::RootNotCompound`]), the MUTF-8 root name (validated, ignored),
    /// and the compound depth push.
    pub fn begin_root(&mut self) -> Result<(), Error> {
        if self.r.byte()? != crate::tag_id::COMPOUND {
            return Err(Error::RootNotCompound);
        }
        visit_utf(&mut self.r, |_| ())?;
        self.acc.push_depth()
    }

    /// Absolute byte offset into the input — pairs with [`Cursor::seek`] for
    /// lookahead passes.
    #[inline]
    pub fn offset(&self) -> usize {
        self.r.off
    }

    /// Rewind to a previously returned [`Cursor::offset`]. Depth counters are
    /// untouched: an offset is only meaningful for a position the cursor
    /// reached with the same outstanding depth as now.
    #[inline]
    pub fn seek(&mut self, offset: usize) {
        let clamped = offset.min(self.orig.len());
        self.r.cur = &self.orig[clamped..];
        self.r.off = clamped;
    }

    /// Enter a compound payload (`CompoundTag.TYPE.load`): pushes the depth
    /// level. Iterate entries with [`Cursor::next_key`], finish with
    /// [`Cursor::compound_end`].
    #[inline]
    pub fn compound_begin(&mut self) -> Result<(), Error> {
        self.acc.push_depth()
    }

    /// `readCompound` entry step: reads the next entry's tag id and name.
    /// `Ok(None)` at the `End` marker (id 0); otherwise the entry id
    /// (validated `1..=12`) and its raw MUTF-8 name bytes, borrowed from the
    /// input — ASCII names match on `b"key"` with no allocation, and every
    /// name is MUTF-8-validated like the DOM reader ([`Cursor::decode_key`]
    /// decodes one for storage).
    #[inline]
    pub fn next_key(&mut self) -> Result<Option<(u8, &'a [u8])>, Error> {
        let id = self.r.byte()?;
        if id == 0 {
            return Ok(None);
        }
        if id > 12 {
            return Err(Error::InvalidTagId(id));
        }
        let len = self.r.u16()? as usize;
        let key = self.r.take(len)?;
        if !mutf8::is_plain_mutf8_ascii(key) {
            mutf8::decode(key)?; // validate, as `visit_utf` does
        }
        Ok(Some((id, key)))
    }

    /// Pop the compound's depth level after [`Cursor::next_key`] returned
    /// `None`.
    #[inline]
    pub fn compound_end(&mut self) {
        self.acc.pop_depth();
    }

    /// `ListTag.TYPE.load` header: pushes depth, reads element id + count.
    /// Same errors as the DOM reader (`ListMissingType`,
    /// `NegativeListLength`). Elements are consumed by the caller (primitive
    /// reads, `compound_begin`, or [`Cursor::skip`]); finish with
    /// [`Cursor::list_end`].
    #[inline]
    pub fn list_begin(&mut self) -> Result<(u8, usize), Error> {
        self.acc.push_depth()?;
        let element_id = self.r.byte()?;
        let count = self.r.i32()?;
        if count < 0 {
            return Err(Error::NegativeListLength(count));
        }
        if element_id == 0 && count > 0 {
            return Err(Error::ListMissingType);
        }
        Ok((element_id, count as usize))
    }

    /// Pop the list's depth level after its elements are consumed.
    #[inline]
    pub fn list_end(&mut self) {
        self.acc.pop_depth();
    }

    // --- primitives (`DataInput.read*` / tag `load` bodies) ---

    #[inline]
    pub fn byte(&mut self) -> Result<u8, Error> {
        self.r.byte()
    }
    #[inline]
    pub fn i8(&mut self) -> Result<i8, Error> {
        Ok(self.r.byte()? as i8)
    }
    #[inline]
    pub fn i16(&mut self) -> Result<i16, Error> {
        self.r.i16()
    }
    #[inline]
    pub fn i32(&mut self) -> Result<i32, Error> {
        self.r.i32()
    }
    #[inline]
    pub fn i64(&mut self) -> Result<i64, Error> {
        self.r.i64()
    }
    #[inline]
    pub fn f32(&mut self) -> Result<f32, Error> {
        self.r.f32()
    }
    #[inline]
    pub fn f64(&mut self) -> Result<f64, Error> {
        self.r.f64()
    }

    /// `DataInput.readUTF` — `u16` length + MUTF-8 payload, decoded.
    #[inline]
    pub fn string(&mut self) -> Result<String, Error> {
        self.r.utf()
    }

    /// `readUTF` without a `String` when the bytes are plain ASCII (the
    /// common case for registry ids): borrows from the input. Non-ASCII
    /// values decode through the same path as [`Cursor::string`] and come
    /// back owned.
    #[inline]
    pub fn string_ref(&mut self) -> Result<std::borrow::Cow<'a, str>, Error> {
        let len = self.r.u16()? as usize;
        let bytes = self.r.take(len)?;
        if mutf8::is_plain_mutf8_ascii(bytes) {
            // ASCII MUTF-8 is plain UTF-8.
            Ok(std::borrow::Cow::Borrowed(unsafe {
                std::str::from_utf8_unchecked(bytes)
            }))
        } else {
            Ok(std::borrow::Cow::Owned(mutf8::decode(bytes)?))
        }
    }

    /// Raw payload bytes of a known width.
    #[inline]
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        self.r.take(n)
    }

    /// `ByteArrayTag.load`: `i32` length + raw bytes, borrowed — no `Vec<i8>`.
    #[inline]
    pub fn byte_array(&mut self) -> Result<&'a [u8], Error> {
        let len = self.r.i32()?;
        let len = usize::try_from(len).map_err(|_| Error::NegativeArrayLength(len))?;
        self.r.take(len)
    }

    /// `IntArrayTag.load`: `i32` length + big-endian `i32`s, decoded.
    pub fn int_array(&mut self) -> Result<Vec<i32>, Error> {
        let len = self.r.i32()?;
        let len = usize::try_from(len).map_err(|_| Error::NegativeArrayLength(len))?;
        if len > self.r.cur.len() / 4 {
            return Err(Error::UnexpectedEof);
        }
        let raw = self.r.take(len * 4)?;
        Ok(decode_be_ints(raw, len))
    }

    /// `LongArrayTag.load`: `i32` length + big-endian `i64`s, decoded.
    pub fn long_array(&mut self) -> Result<Vec<i64>, Error> {
        let len = self.r.i32()?;
        let len = usize::try_from(len).map_err(|_| Error::NegativeArrayLength(len))?;
        if len > self.r.cur.len() / 8 {
            return Err(Error::UnexpectedEof);
        }
        let raw = self.r.take(len * 8)?;
        Ok(decode_be_longs(raw, len))
    }

    /// Validate and skip one whole payload of the given tag id (the DOM
    /// reader's `skip_payload`): list/compound structures count depth,
    /// arrays honor their declared lengths, strings are MUTF-8-validated.
    #[inline]
    pub fn skip(&mut self, type_id: u8) -> Result<(), Error> {
        skip_payload(&mut self.r, &mut self.acc, type_id)
    }

    /// Materialize one payload as a DOM [`Tag`] — the same decode as
    /// `read_payload`, including list `{"": v}` unwrapping. For subtree
    /// fields the caller preserves verbatim or hands to a DOM consumer.
    #[inline]
    pub fn read_tag(&mut self, type_id: u8) -> Result<Tag, Error> {
        read_payload(&mut self.r, &mut self.acc, type_id)
    }

    /// Decode a raw MUTF-8 byte sequence the way [`Cursor::string`] would —
    /// for keys borrowed via [`Cursor::next_key`] that must be stored.
    pub fn decode_key(key: &[u8]) -> Result<String, Error> {
        if mutf8::is_plain_mutf8_ascii(key) {
            Ok(unsafe { std::str::from_utf8_unchecked(key) }.to_string())
        } else {
            mutf8::decode(key)
        }
    }
}

#[cfg(test)]
mod network_depth_tests {
    use super::*;

    /// Network NBT of `depth` nested compounds, each entry named "a".
    fn network_nested(depth: usize) -> Vec<u8> {
        let mut payload = vec![0u8];
        for _ in 0..depth {
            let mut p = vec![0x0a, 0x00, 0x01, b'a'];
            p.extend_from_slice(&payload);
            p.push(0x00);
            payload = p;
        }
        let mut out = vec![0x0a];
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn network_depth_is_capped_on_a_server_stack() {
        crate::run_on_decode_stack(|| {
            // `d` nested entries inside the root compound make `d + 1` compounds;
            // the cap admits exactly MAX_DEPTH of them.
            let max = Accounter::MAX_DEPTH as usize;
            assert!(read_network(&mut network_nested(max - 1).as_slice()).is_ok());
            assert!(read_network(&mut network_nested(max).as_slice()).is_err());
        });
    }

    /// On-disk NBT (`read_named`, the chunk and entity IO workers) reads with
    /// the unlimited accounter, depth `MAX_DEPTH`. The root is a compound too,
    /// so `d` nested entries make `d + 1` compounds.
    #[test]
    fn on_disk_depth_is_capped_on_a_server_stack() {
        crate::run_on_decode_stack(|| {
            let max = Accounter::MAX_DEPTH as usize;
            let named = |d: usize| {
                let net = network_nested(d);
                // Network form is `0x0a` + payload; named form is `0x0a` + name + payload.
                let mut out = vec![0x0a, 0x00, 0x00];
                out.extend_from_slice(&net[1..]);
                out
            };
            assert!(read_named(&named(max - 1)).is_ok());
            assert!(read_named(&named(max)).is_err());
        });
    }
}
