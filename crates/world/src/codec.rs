//! Tiny write helpers mirroring `FriendlyByteBuf` primitives used by the
//! chunk formats. VarInt encoding is delegated to `mc_protocol::VarInt`.

use mc_protocol::{Encode, VarInt};

/// `VarInt.write` / `FriendlyByteBuf.writeVarInt`.
#[inline]
pub fn write_varint(out: &mut Vec<u8>, value: i32) {
    VarInt(value).encode(out);
}

/// `VarInt.getByteSize`.
#[inline]
pub fn varint_len(value: i32) -> usize {
    // size = ceil(bits_used / 7), min 1, max 5 (VarInt.getByteSize).
    let v = value as u32;
    (((38 - v.leading_zeros()) / 7).max(1)) as usize
}

/// `FriendlyByteBuf.writeFixedSizeLongArray` — big-endian, no length prefix.
#[inline]
pub fn write_longs_be(out: &mut Vec<u8>, longs: &[u64]) {
    let byte_len = longs.len() * 8;
    out.reserve(byte_len);
    let base = out.len();
    // SAFETY: `out.reserve(byte_len)` guarantees capacity for `base + byte_len`,
    // and every byte in `base..base + byte_len` is written before `set_len`.
    unsafe {
        let mut dst = out.as_mut_ptr().add(base);
        for &l in longs {
            dst.cast::<[u8; 8]>().write_unaligned(l.to_be_bytes());
            dst = dst.add(8);
        }
        out.set_len(base + byte_len);
    }
}

/// `FriendlyByteBuf.writeLongArray` — VarInt length + big-endian longs.
#[inline]
pub fn write_long_array(out: &mut Vec<u8>, longs: &[u64]) {
    write_varint(out, longs.len() as i32);
    write_longs_be(out, longs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_len_matches() {
        for (v, l) in [(0i32, 1usize), (127, 1), (128, 2), (255, 2), (-1, 5), (i32::MAX, 5)] {
            assert_eq!(varint_len(v), l, "{v}");
        }
    }

    #[test]
    fn write_longs_be_matches_reference() {
        for len in [0usize, 1, 7, 37, 512] {
            let longs: Vec<u64> = (0..len as u64)
                .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x0123_4567_89AB_CDEF)
                .collect();
            let mut expected = Vec::new();
            for &l in &longs {
                expected.extend_from_slice(&l.to_be_bytes());
            }
            let mut actual = Vec::new();
            write_longs_be(&mut actual, &longs);
            assert_eq!(actual, expected, "len={len}");
        }
    }
}
