//! Java modified UTF-8 (MUTF-8) — `java.io.DataOutput.writeUTF` /
//! `DataInput.readUTF` semantics, used for every NBT string and key
//! (`net.minecraft.nbt.StringTag`, `CompoundTag`).
//!
//! Differences from UTF-8:
//! - `U+0000` encodes as the two-byte overlong form `0xC0 0x80` (never `0x00`).
//! - Supplementary characters (> U+FFFF) are encoded as a UTF-16 surrogate pair,
//!   each surrogate as its own 3-byte sequence (6 bytes total).
//! - The payload is prefixed with a big-endian `u16` **byte** length — total
//!   encoded size must fit in 65535 bytes, else `UTFDataFormatException`.
//!
//! On decode (matching `readUTF`): `0x00` never appears, continuation bytes are
//! strict `10xxxxxx`, 4+ byte forms are rejected, and `0xC0 0x80` maps to NUL.
//! A lone surrogate produced by the surrogate-pair decode is replaced with
//! `U+FFFD` (Rust `String` can't hold it; Java keeps it — write path will emit
//! U+FFFD's 3-byte encoding on re-serialize, a tiny lossy edge).

use crate::Error;

/// Byte-length limit for a `writeUTF` string payload (`u16` field).
pub const MAX_UTF_BYTES: usize = u16::MAX as usize;

/// True iff every byte is non-NUL ASCII (`0x01..=0x7F`). Single comparison per
/// byte so hot ASCII callers avoid a separate `is_ascii` + `contains(&0)` pass.
#[inline]
pub(crate) fn is_plain_mutf8_ascii(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b.wrapping_sub(1) < 0x7F)
}

/// True iff valid UTF-8 `&str` `s` has identical UTF-8 and MUTF-8 bytes (no
/// `U+0000`, which encodes as `C0 80`, and no supplementary code point >=
/// `U+10000`, whose UTF-8 lead byte is `>= 0xF0`).
#[inline]
fn is_plain_mutf8_str(s: &str) -> bool {
    s.bytes().all(|b| b.wrapping_sub(1) < 0xEF)
}

/// Decode a MUTF-8 byte payload (without the length prefix).
///
/// Fast path: non-NUL ASCII (`0x01..=0x7F`) in one pass, then plain UTF-8
/// without NUL (`0x00`), then the strict Java-style decoder.
pub fn decode(bytes: &[u8]) -> Result<String, Error> {
    if is_plain_mutf8_ascii(bytes) {
        // SAFETY: every byte is in `0x01..=0x7F`, valid UTF-8 and valid MUTF-8.
        return Ok(unsafe { std::str::from_utf8_unchecked(bytes) }.to_owned());
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        // Plain UTF-8 is also valid MUTF-8 unless it contains a NUL, which vanilla
        // never emits as raw 0x00 (writeUTF uses C0 80). Java readUTF would reject
        // a raw 0x00 byte, so reject it here too rather than silently accepting.
        if !s.as_bytes().contains(&0) {
            return Ok(s.to_owned());
        }
    }
    decode_slow(bytes)
}

fn decode_slow(bytes: &[u8]) -> Result<String, Error> {
    // Worst case: all 3-byte units → bytes.len() UTF-16 units.
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let a = bytes[i];
        match a {
            0x00 => return Err(Error::InvalidMutf8 { offset: i }),
            0x01..=0x7F => {
                units.push(a as u16);
                i += 1;
            }
            0xC0..=0xDF => {
                let b = *bytes.get(i + 1).ok_or(Error::InvalidMutf8 { offset: i })?;
                if b & 0xC0 != 0x80 {
                    return Err(Error::InvalidMutf8 { offset: i });
                }
                units.push((((a as u16) & 0x1F) << 6) | ((b as u16) & 0x3F));
                i += 2;
            }
            0xE0..=0xEF => {
                let b = *bytes.get(i + 1).ok_or(Error::InvalidMutf8 { offset: i })?;
                let c = *bytes.get(i + 2).ok_or(Error::InvalidMutf8 { offset: i })?;
                if b & 0xC0 != 0x80 || c & 0xC0 != 0x80 {
                    return Err(Error::InvalidMutf8 { offset: i });
                }
                units.push(
                    (((a as u16) & 0x0F) << 12)
                        | (((b as u16) & 0x3F) << 6)
                        | ((c as u16) & 0x3F),
                );
                i += 3;
            }
            // Continuation byte as leader, or a 4-byte-form lead: Java rejects
            // both with UTFDataFormatException.
            _ => return Err(Error::InvalidMutf8 { offset: i }),
        }
    }
    // U+FFFD replacement for lone surrogates; see module docs.
    Ok(String::from_utf16_lossy(&units))
}

/// Encoded MUTF-8 byte length of `s`, or `None` if it exceeds the 65535-byte
/// `u16` limit (Java: `UTFDataFormatException "encoded string too long"`).
pub fn encoded_len(s: &str) -> Option<usize> {
    if is_plain_mutf8_str(s) {
        return (s.len() <= MAX_UTF_BYTES).then_some(s.len());
    }
    let mut n = 0usize;
    for unit in s.encode_utf16() {
        n += match unit {
            0x0001..=0x007F => 1,
            0x0000 | 0x0080..=0x07FF => 2,
            _ => 3,
        };
        if n > MAX_UTF_BYTES {
            return None;
        }
    }
    Some(n)
}

/// Append the MUTF-8 encoding of `s` (without length prefix) to `out`.
/// Panics-free: callers must check [`encoded_len`] first if a limit applies.
pub fn encode_into(s: &str, out: &mut Vec<u8>) {
    if is_plain_mutf8_str(s) {
        out.extend_from_slice(s.as_bytes());
        return;
    }
    for unit in s.encode_utf16() {
        match unit {
            0x0001..=0x007F => out.push(unit as u8),
            0x0000 | 0x0080..=0x07FF => {
                out.push(0xC0 | (unit >> 6) as u8);
                out.push(0x80 | (unit & 0x3F) as u8);
            }
            _ => {
                out.push(0xE0 | (unit >> 12) as u8);
                out.push(0x80 | ((unit >> 6) & 0x3F) as u8);
                out.push(0x80 | (unit & 0x3F) as u8);
            }
        }
    }
}

/// Encode `s` with its `u16` length prefix, appended to `out`.
pub fn write_utf(out: &mut Vec<u8>, s: &str) -> Result<(), Error> {
    if is_plain_mutf8_str(s) {
        let len = s.len();
        if len > MAX_UTF_BYTES {
            return Err(Error::StringTooLong {
                utf16_len: s.encode_utf16().count(),
            });
        }
        out.reserve(2 + len);
        out.extend_from_slice(&(len as u16).to_be_bytes());
        out.extend_from_slice(s.as_bytes());
        return Ok(());
    }
    let len = encoded_len(s).ok_or_else(|| Error::StringTooLong {
        utf16_len: s.encode_utf16().count(),
    })?;
    out.reserve(2 + len);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    encode_into(s, out);
    Ok(())
}
