//! Primitive wire types, ported from `net.minecraft.network.VarInt`,
//! `VarLong`, `Utf8String`, `FriendlyByteBuf`, `net.minecraft.core.BlockPos`,
//! `SectionPos`, `net.minecraft.util.Mth` and `net.minecraft.network.LpVec3`.

use std::fmt;
use std::str::FromStr;

use mc_data::math::{BlockPos, ChunkPos, Vec3};
use uuid::Uuid;

use crate::{Decode, DecodeError, Encode, take};

/// Port of `net.minecraft.network.VarInt` (max 5 bytes, wraps i32).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarInt(pub i32);

impl VarInt {
    /// `VarInt.getByteSize`
    pub fn byte_size(value: i32) -> usize {
        for i in 1..5 {
            if value & (-1i32) << (i * 7) == 0 {
                return i;
            }
        }
        5
    }
}

impl Encode for VarInt {
    #[inline]
    fn encode(&self, out: &mut Vec<u8>) {
        let mut value = self.0 as u32;
        while value & !0x7f != 0 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
}

impl<'a> Decode<'a> for VarInt {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let mut out: u32 = 0;
        let mut bytes = 0;
        loop {
            if bytes == 5 {
                return Err(DecodeError::VarIntTooBig);
            }
            let byte = take(r, 1)?[0];
            out |= ((byte & 0x7f) as u32) << (bytes * 7);
            bytes += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(VarInt(out as i32))
    }
}

/// Port of `net.minecraft.network.VarLong` (max 10 bytes, wraps i64).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarLong(pub i64);

impl VarLong {
    pub fn byte_size(value: i64) -> usize {
        for i in 1..10 {
            if value & (-1i64) << (i * 7) == 0 {
                return i;
            }
        }
        10
    }
}

impl Encode for VarLong {
    #[inline]
    fn encode(&self, out: &mut Vec<u8>) {
        let mut value = self.0 as u64;
        while value & !0x7f != 0 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
}

impl<'a> Decode<'a> for VarLong {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let mut out: u64 = 0;
        let mut bytes = 0;
        loop {
            if bytes == 10 {
                return Err(DecodeError::VarLongTooBig);
            }
            let byte = take(r, 1)?[0];
            out |= ((byte & 0x7f) as u64) << (bytes * 7);
            bytes += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(VarLong(out as i64))
    }
}

macro_rules! int_impls {
    ($t:ty, $bytes:expr) => {
        impl Encode for $t {
            #[inline]
            fn encode(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_be_bytes());
            }
        }
        impl<'a> Decode<'a> for $t {
            #[inline]
            fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
                let b = take(r, $bytes)?;
                Ok(<$t>::from_be_bytes(b.try_into().unwrap()))
            }
        }
    };
}
int_impls!(i8, 1);
int_impls!(u8, 1);
int_impls!(i16, 2);
int_impls!(u16, 2);
int_impls!(i32, 4);
int_impls!(u32, 4);
int_impls!(i64, 8);
int_impls!(u64, 8);
int_impls!(f32, 4);
int_impls!(f64, 8);

impl Encode for bool {
    #[inline]
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
}
impl<'a> Decode<'a> for bool {
    #[inline]
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(take(r, 1)?[0] != 0)
    }
}

/// Out-of-bounds behavior of a vanilla ordinal stream codec.
#[derive(Clone, Copy)]
pub(crate) enum EnumOutOfBounds {
    /// `FriendlyByteBuf.readEnum` indexes the enum array and throws.
    Throw,
    /// `ByIdMap.OutOfBoundsStrategy.ZERO`.
    Zero,
    /// `ByIdMap.OutOfBoundsStrategy.WRAP` (`Mth.positiveModulo`).
    Wrap,
}

/// Decode a VarInt enum ordinal with vanilla's codec-specific bounds strategy.
/// `ByIdMap.continuous` (`ByIdMap`) and
/// `FriendlyByteBuf.readEnum` (`FriendlyByteBuf`).
pub(crate) fn read_enum(
    r: &mut &[u8],
    what: &'static str,
    len: i32,
    out_of_bounds: EnumOutOfBounds,
) -> Result<i32, DecodeError> {
    let id = VarInt::decode(r)?.0;
    if (0..len).contains(&id) {
        return Ok(id);
    }
    match out_of_bounds {
        EnumOutOfBounds::Throw => Err(DecodeError::InvalidEnum { what, id }),
        EnumOutOfBounds::Zero => Ok(0),
        EnumOutOfBounds::Wrap => Ok(id.rem_euclid(len)),
    }
}

/// Default maximum string length used by `FriendlyByteBuf.readUtf()`.
pub const MAX_STRING_CHARS: usize = 32767;
/// Byte-budget multiplier used by `ByteBufUtil.utf8MaxBytes`: 3 bytes/char.
pub const MAX_UTF8_BYTES_PER_CHAR: usize = 3;

/// `Utf8String.read(input, max_length)` — max in *chars*, 3*max in bytes.
pub fn read_utf8<'a>(r: &mut &'a [u8], max_chars: usize) -> Result<String, DecodeError> {
    let max_bytes = max_chars * MAX_UTF8_BYTES_PER_CHAR;
    let len = VarInt::decode(r)?.0;
    if len < 0 {
        return Err(DecodeError::Other("negative string length".into()));
    }
    let len = len as usize;
    if len > max_bytes {
        return Err(DecodeError::StringBytesTooLong { length: len, max: max_bytes });
    }
    let bytes = take(r, len)?;
    let s = std::str::from_utf8(bytes)?;
    if s.chars().count() > max_chars {
        return Err(DecodeError::StringTooLong { length: s.chars().count(), max: max_chars });
    }
    Ok(s.to_owned())
}

/// Write a `Utf8String` within its character and byte budgets. Dynamic packet
/// fields may exceed those budgets; emit the longest valid prefix instead.
pub fn write_utf8(out: &mut Vec<u8>, value: &str, max_chars: usize) {
    let max_bytes = max_chars.saturating_mul(MAX_UTF8_BYTES_PER_CHAR).min(i32::MAX as usize);
    let mut end = value.len();
    // If the bytes fit in both budgets, so does the character count.
    if end > max_chars || end > max_bytes {
        end = value.char_indices().nth(max_chars).map_or(end, |(i, _)| i).min(max_bytes);
        while !value.is_char_boundary(end) {
            end -= 1;
        }
    }
    if end != value.len() {
        tracing::warn!(bytes = value.len(), written_bytes = end, max_chars, "truncated protocol string");
    }
    VarInt(end as i32).encode(out);
    out.extend_from_slice(&value.as_bytes()[..end]);
}

impl Encode for String {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, self, MAX_STRING_CHARS);
    }
}
impl Encode for &str {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, self, MAX_STRING_CHARS);
    }
}
impl<'a> Decode<'a> for String {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        read_utf8(r, MAX_STRING_CHARS)
    }
}

/// `Identifier` ("namespace:path"), used for registry names and channel names.
/// `net.minecraft.resources.Identifier`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Identifier {
    pub namespace: String,
    pub path: String,
}

impl Identifier {
    pub fn new(namespace: impl Into<String>, path: impl Into<String>) -> Self {
        Self { namespace: namespace.into(), path: path.into() }
    }
    /// `Identifier.withDefaultNamespace(path)` — `minecraft:`.
    pub fn vanilla(path: impl Into<String>) -> Self {
        Self::new("minecraft", path)
    }
    pub fn is_vanilla(&self) -> bool {
        self.namespace == "minecraft"
    }
}

impl fmt::Display for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.path)
    }
}

impl FromStr for Identifier {
    type Err = DecodeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Identifier.parse: namespace = chars [a-z0-9_.-], path same + /; default ns minecraft.
        let (ns, path) = match s.split_once(':') {
            Some((ns, p)) => (ns, p),
            None => ("minecraft", s),
        };
        let valid = |t: &str, allow_slash: bool| {
            !t.is_empty()
                && t.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') || (allow_slash && c == '/'))
        };
        if !valid(ns, false) || !valid(path, true) {
            return Err(DecodeError::InvalidIdentifier(s.to_string()));
        }
        Ok(Identifier::new(ns, path))
    }
}

impl Encode for Identifier {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.to_string(), MAX_STRING_CHARS);
    }
}
impl<'a> Decode<'a> for Identifier {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        read_utf8(r, MAX_STRING_CHARS)?.parse()
    }
}

impl Encode for Uuid {
    fn encode(&self, out: &mut Vec<u8>) {
        // FriendlyByteBuf.writeUUID: most-significant then least-significant.
        let (msb, lsb) = self.as_u64_pair();
        msb.encode(out);
        lsb.encode(out);
    }
}
impl<'a> Decode<'a> for Uuid {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Uuid::from_u64_pair(u64::decode(r)?, u64::decode(r)?))
    }
}

/// Packed `BlockPos` long: 26 bits x | 12 bits y | 26 bits z.
/// `net.minecraft.core.BlockPos.asLong/of`.
pub const BLOCK_POS_X_BITS: u32 = 26;
pub const BLOCK_POS_Y_BITS: u32 = 12;

#[inline]
pub fn block_pos_as_long(x: i32, y: i32, z: i32) -> u64 {
    let x = (x as i64 & ((1 << BLOCK_POS_X_BITS) - 1)) as u64;
    let y = (y as i64 & ((1 << BLOCK_POS_Y_BITS) - 1)) as u64;
    let z = (z as i64 & ((1 << BLOCK_POS_X_BITS) - 1)) as u64;
    (x << (BLOCK_POS_Y_BITS + BLOCK_POS_X_BITS)) | y | (z << BLOCK_POS_Y_BITS)
}

#[inline]
pub fn block_pos_from_long(packed: u64) -> BlockPos {
    // Sign-extend the two 26-bit horizontal fields and the 12-bit y field.
    let p = packed as i64;
    let x = (p << (64 - 38 - 26) >> (64 - 26)) as i32;
    let y = (p << (64 - 12) >> (64 - 12)) as i32;
    let z = (p << (64 - 12 - 26) >> (64 - 26)) as i32;
    BlockPos { x, y, z }
}

impl Encode for BlockPos {
    fn encode(&self, out: &mut Vec<u8>) {
        block_pos_as_long(self.x, self.y, self.z).encode(out);
    }
}
impl<'a> Decode<'a> for BlockPos {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(block_pos_from_long(u64::decode(r)?))
    }
}

impl Encode for ChunkPos {
    fn encode(&self, out: &mut Vec<u8>) {
        // ChunkPos.pack: x | z << 32, both unsigned-masked.
        let v = (self.x as u64 & 0xffff_ffff) | ((self.z as u64 & 0xffff_ffff) << 32);
        v.encode(out);
    }
}
impl<'a> Decode<'a> for ChunkPos {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let v = u64::decode(r)?;
        Ok(ChunkPos { x: v as u32 as i32, z: (v >> 32) as u32 as i32 })
    }
}

/// Section position packed into a long: 22 bits x | 20 bits y | 22 bits z.
/// `net.minecraft.core.SectionPos.asLong/of`.
#[inline]
pub fn section_pos_as_long(x: i32, y: i32, z: i32) -> u64 {
    ((x as i64 & 0x3fffff) as u64) << 42 | (y as i64 & 0xfffff) as u64 | ((z as i64 & 0x3fffff) as u64) << 20
}

#[inline]
pub fn section_pos_from_long(packed: u64) -> (i32, i32, i32) {
    let p = packed as i64;
    ((p >> 42) as i32, (p << 44 >> 44) as i32, (p << 22 >> 42) as i32)
}

/// Absolute world position as three f64s (`Vec3.STREAM_CODEC`).
impl Encode for Vec3 {
    fn encode(&self, out: &mut Vec<u8>) {
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
    }
}
impl<'a> Decode<'a> for Vec3 {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Vec3 { x: f64::decode(r)?, y: f64::decode(r)?, z: f64::decode(r)? })
    }
}

/// Low-precision `Vec3` used for entity velocity/offsets in 26.1
/// (`net.minecraft.network.LpVec3`, `Vec3.LP_STREAM_CODEC`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LpVec3(pub Vec3);

const LP_DATA_BITS_MASK: i64 = 0x7fff;
const LP_MAX_QUANTIZED: f64 = 32766.0;
const LP_ABS_MAX: f64 = 1.717_986_918_3e10;
const LP_ABS_MIN: f64 = 3.051_944_088_384_301e-5;

impl Encode for LpVec3 {
    fn encode(&self, out: &mut Vec<u8>) {
        // LpVec3.write
        let sanitize = |v: f64| if v.is_nan() { 0.0 } else { v.clamp(-LP_ABS_MAX, LP_ABS_MAX) };
        let x = sanitize(self.0.x);
        let y = sanitize(self.0.y);
        let z = sanitize(self.0.z);
        let chessboard = x.abs().max(y.abs()).max(z.abs());
        if chessboard < LP_ABS_MIN {
            out.push(0);
            return;
        }
        let scale = chessboard.ceil() as i64;
        let partial = scale & 3 != scale;
        let markers: i64 = if partial { scale & 3 | 4 } else { scale };
        let pack = |v: f64| -> i64 { ((v * 0.5 + 0.5) * LP_MAX_QUANTIZED).round() as i64 };
        let buffer: i64 = markers | pack(x / scale as f64) << 3 | pack(y / scale as f64) << 18 | pack(z / scale as f64) << 33;
        out.push(buffer as u8);
        out.push((buffer >> 8) as u8);
        out.extend_from_slice(&((buffer >> 16) as u32).to_be_bytes());
        if partial {
            VarInt((scale >> 2) as i32).encode(out);
        }
    }
}
impl<'a> Decode<'a> for LpVec3 {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        // LpVec3.read
        let lowest = take(r, 1)?[0] as i64;
        if lowest == 0 {
            return Ok(LpVec3(Vec3::default()));
        }
        let middle = take(r, 1)?[0] as i64;
        let highest = u32::decode(r)? as i64;
        let buffer = highest << 16 | middle << 8 | lowest;
        let mut scale = lowest & 3;
        if lowest & 4 == 4 {
            scale |= (VarInt::decode(r)?.0 as i64 & 0xffff_ffff) << 2;
        }
        let unpack = |v: i64| -> f64 { (v & LP_DATA_BITS_MASK).min(32766) as f64 * 2.0 / LP_MAX_QUANTIZED - 1.0 };
        Ok(LpVec3(Vec3 {
            x: unpack(buffer >> 3) * scale as f64,
            y: unpack(buffer >> 18) * scale as f64,
            z: unpack(buffer >> 33) * scale as f64,
        }))
    }
}

/// Angle quantized to one byte (`Mth.packDegrees`/`unpackDegrees`,
/// `ByteBufCodecs.ROTATION_BYTE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Angle(pub u8);

impl Angle {
    #[inline]
    pub fn from_degrees(deg: f32) -> Self {
        Angle((deg * 256.0 / 360.0).floor() as i32 as i8 as u8)
    }
    #[inline]
    pub fn to_degrees(self) -> f32 {
        (self.0 as i8 as f32) * 360.0 / 256.0
    }
}

impl Encode for Angle {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
}
impl<'a> Decode<'a> for Angle {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Angle(u8::decode(r)?))
    }
}

/// Java `BitSet`: little-endian bit numbering, stored as `Vec<u64>` words.
/// `FriendlyByteBuf.readBitSet` = `BitSet.valueOf(long[])`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BitSet(pub Vec<u64>);

impl BitSet {
    pub fn new() -> Self {
        Self(Vec::new())
    }
    pub fn with_capacity_bits(bits: usize) -> Self {
        Self(vec![0; bits.div_ceil(64)])
    }
    #[inline]
    pub fn get(&self, bit: usize) -> bool {
        self.0.get(bit >> 6).map(|w| w >> (bit & 63) & 1 != 0).unwrap_or(false)
    }
    #[inline]
    pub fn set(&mut self, bit: usize) {
        let word = bit >> 6;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1u64 << (bit & 63);
    }
    /// Logical length: index of highest set bit + 1 (Java `BitSet.length`).
    pub fn length(&self) -> usize {
        for (i, w) in self.0.iter().enumerate().rev() {
            if *w != 0 {
                return i * 64 + (64 - w.leading_zeros() as usize);
            }
        }
        0
    }
    /// From little-endian byte array (`BitSet.valueOf(byte[])`).
    pub fn from_bytes_le(bytes: &[u8]) -> Self {
        let mut words = vec![0u64; bytes.len().div_ceil(8)];
        for (i, b) in bytes.iter().enumerate() {
            words[i >> 3] |= (*b as u64) << ((i & 7) * 8);
        }
        Self(words)
    }
    /// To little-endian bytes, dropping trailing zero bytes.
    pub fn to_bytes_le(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.len() * 8);
        for w in &self.0 {
            out.extend_from_slice(&w.to_le_bytes());
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }
    /// Words as Java would produce them (`BitSet.toLongArray` — no trailing zeros).
    pub fn to_words_trimmed(&self) -> Vec<u64> {
        let mut v = self.0.clone();
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    }
}

/// VarInt-length-prefixed `BitSet` — 26.3's `ByteBufCodecs.BIT_SET`
/// (`ByteBufCodecs`): `decode` is
/// `BitSet.valueOf(FriendlyByteBuf.readByteArray(input))`, `encode` is
/// `FriendlyByteBuf.writeByteArray(output, value.toByteArray())`. So the
/// prefix counts **bytes** (not longs) and the payload is little-endian
/// bytes with trailing zeros dropped. 26.2's `writeBitSet`/`readBitSet`
/// (`FriendlyByteBuf.writeLongArray`) is gone: all three 26.3 users of the
/// old form — `ClientboundLightUpdatePacketData`'s four masks
/// (`ClientboundLightUpdatePacketData`) and
/// `FilterMask.PARTIALLY_FILTERED` (`FilterMask`) — moved to
/// `BIT_SET`, so no 26.3 packet still writes the long-array shape.
impl Encode for BitSet {
    fn encode(&self, out: &mut Vec<u8>) {
        write_byte_array(out, &self.to_bytes_le());
    }
}
impl<'a> Decode<'a> for BitSet {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        // `readByteArray()` with no limit: the length may not exceed what is left.
        let bytes = read_byte_array(r, r.len())?;
        Ok(BitSet::from_bytes_le(bytes))
    }
}

/// `FriendlyByteBuf.readFixedBitSet(size)`: ceil(size/8) raw bytes.
pub fn read_fixed_bitset<'a>(r: &mut &'a [u8], bits: usize) -> Result<BitSet, DecodeError> {
    let bytes = take(r, bits.div_ceil(8))?;
    Ok(BitSet::from_bytes_le(bytes))
}

pub fn write_fixed_bitset(out: &mut Vec<u8>, bitset: &BitSet, bits: usize) {
    if bitset.length() > bits {
        panic!("BitSet larger than expected size");
    }
    let bytes = bitset.to_bytes_le();
    let needed = bits.div_ceil(8);
    out.extend_from_slice(&bytes[..bytes.len().min(needed)]);
    out.resize(out.len() + needed.saturating_sub(bytes.len()), 0);
}

/// `FriendlyByteBuf.writeByteArray` / `readByteArray(maxSize)`.
pub fn write_byte_array(out: &mut Vec<u8>, bytes: &[u8]) {
    VarInt(bytes.len() as i32).encode(out);
    out.extend_from_slice(bytes);
}

pub fn read_byte_array<'a>(r: &mut &'a [u8], max: usize) -> Result<&'a [u8], DecodeError> {
    let len = VarInt::decode(r)?.0;
    if len < 0 {
        return Err(DecodeError::Other("negative byte array length".into()));
    }
    if len as usize > max {
        return Err(DecodeError::TooManyElements(len as usize, max));
    }
    take(r, len as usize)
}

/// `FriendlyByteBuf.writeLongArray` (VarInt count + i64s).
pub fn write_long_array(out: &mut Vec<u8>, longs: &[u64]) {
    VarInt(longs.len() as i32).encode(out);
    for v in longs {
        (*v as i64).encode(out);
    }
}

pub fn read_long_array<'a>(r: &mut &'a [u8], max: usize) -> Result<Vec<u64>, DecodeError> {
    let len = VarInt::decode(r)?.0;
    let max = max.min(r.len() / 8);
    if len < 0 || len as usize > max {
        return Err(DecodeError::TooManyElements(len.max(0) as usize, max));
    }
    let mut out = Vec::with_capacity(len as usize);
    for _ in 0..len {
        out.push(u64::decode(r)?);
    }
    Ok(out)
}

/// `FriendlyByteBuf.writeVarIntArray`.
pub fn write_var_int_array(out: &mut Vec<u8>, ints: &[i32]) {
    VarInt(ints.len() as i32).encode(out);
    for v in ints {
        VarInt(*v).encode(out);
    }
}

pub fn read_var_int_array<'a>(r: &mut &'a [u8], max: usize) -> Result<Vec<i32>, DecodeError> {
    let len = VarInt::decode(r)?.0;
    if len < 0 || len as usize > max {
        return Err(DecodeError::TooManyElements(len.max(0) as usize, max));
    }
    let mut out = Vec::with_capacity((len as usize).min(r.len()));
    for _ in 0..len {
        out.push(VarInt::decode(r)?.0);
    }
    Ok(out)
}

/// `writeIntIdList` — VarInt list (used by `remove_entities`).
pub fn write_int_id_list(out: &mut Vec<u8>, ids: &[i32]) {
    write_var_int_array(out, ids);
}

/// `Optional` — boolean flag + value (`ByteBufCodecs.optional`).
impl<T: Encode> Encode for Option<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Some(v) => {
                true.encode(out);
                v.encode(out);
            }
            None => false.encode(out),
        }
    }
}
impl<'a, T: Decode<'a>> Decode<'a> for Option<T> {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        if bool::decode(r)? { Ok(Some(T::decode(r)?)) } else { Ok(None) }
    }
}

/// VarInt-count-prefixed `Vec<T>` (`ByteBufCodecs.list`, unlimited).
impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.len() as i32).encode(out);
        for v in self {
            v.encode(out);
        }
    }
}
impl<'a, T: Decode<'a>> Decode<'a> for Vec<T> {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let len = VarInt::decode(r)?.0;
        // Every element occupies at least one byte, so a count above the bytes left cannot decode. Refusing it here
        // stops a zero-width element type from spinning the loop for a 2^31 count with no input behind it.
        if len < 0 || len as usize > r.len() {
            return Err(DecodeError::TooManyElements(len.max(0) as usize, r.len()));
        }
        let mut out = Vec::with_capacity((len as usize).min(65536));
        for _ in 0..len {
            out.push(T::decode(r)?);
        }
        Ok(out)
    }
}

/// Read `n` VarInt-counted elements with a hard limit (`ByteBufCodecs.readCount`).
pub fn read_count(r: &mut &[u8], max: usize) -> Result<usize, DecodeError> {
    let n = VarInt::decode(r)?.0;
    if n < 0 {
        return Err(DecodeError::Other("negative element count".into()));
    }
    if n as usize > max {
        return Err(DecodeError::TooManyElements(n as usize, max));
    }
    Ok(n as usize)
}

pub fn write_count(out: &mut Vec<u8>, n: usize, max: usize) {
    assert!(n <= max, "{n} elements exceeded max size of {max}");
    VarInt(n as i32).encode(out);
}

/// `Instant` — epoch milliseconds as i64 (`FriendlyByteBuf.readInstant`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Instant(pub i64);

impl Encode for Instant {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
}
impl<'a> Decode<'a> for Instant {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Instant(i64::decode(r)?))
    }
}

/// `Direction` (3D data order: 0 down, 1 up, 2 north, 3 south, 4 west, 5 east;
/// `Direction.STREAM_CODEC` = VarInt of this value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Direction(pub u8);

impl Direction {
    pub fn to_id(self) -> i32 {
        self.0 as i32
    }
    pub fn from_id(id: i32) -> Option<Self> {
        (0..=5).contains(&id).then_some(Direction(id as u8))
    }
}
impl Encode for Direction {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.to_id()).encode(out);
    }
}
impl<'a> Decode<'a> for Direction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        Self::from_id(id).ok_or(DecodeError::InvalidEnum { what: "Direction", id })
    }
}

/// `FriendlyByteBuf.readBlockHitResult` — used by `use_item_on`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockHitResult {
    pub pos: BlockPos,
    /// `Direction` 3D data value: 0 down, 1 up, 2 north, 3 south, 4 west, 5 east.
    pub direction: u8,
    pub cursor: Vec3,
    pub inside: bool,
    /// 26.1: `worldBorderHit` flag follows `inside`.
    pub world_border_hit: bool,
}

impl Encode for BlockHitResult {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        VarInt(self.direction as i32).encode(out);
        (self.cursor.x as f32).encode(out);
        (self.cursor.y as f32).encode(out);
        (self.cursor.z as f32).encode(out);
        self.inside.encode(out);
        self.world_border_hit.encode(out);
    }
}
impl<'a> Decode<'a> for BlockHitResult {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(BlockHitResult {
            pos: BlockPos::decode(r)?,
            // `Direction.STREAM_CODEC` uses `ByIdMap.WRAP`
            // (`Direction`), not a truncating cast.
            direction: read_enum(r, "Direction", 6, EnumOutOfBounds::Wrap)? as u8,
            cursor: Vec3 { x: f32::decode(r)? as f64, y: f32::decode(r)? as f64, z: f32::decode(r)? as f64 },
            inside: bool::decode(r)?,
            world_border_hit: bool::decode(r)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T: Encode + for<'a> Decode<'a> + PartialEq + std::fmt::Debug>(v: T) -> T {
        let mut buf = Vec::new();
        v.encode(&mut buf);
        let mut s: &[u8] = &buf;
        let out = T::decode(&mut s).unwrap();
        assert!(s.is_empty(), "trailing bytes");
        assert_eq!(v, out);
        out
    }

    #[test]
    fn varint_edges() {
        for v in [0, 1, 127, 128, 255, 2147483647, -1, -2147483648, 0x0f0f0f0f] {
            roundtrip(VarInt(v));
        }
        // Vanilla bytes: -1 -> 5 bytes of 0xFF then 0x0F
        let mut buf = Vec::new();
        VarInt(-1).encode(&mut buf);
        assert_eq!(buf, [0xff, 0xff, 0xff, 0xff, 0x0f]);
        assert_eq!(VarInt::byte_size(-1), 5);
        assert_eq!(VarInt::byte_size(127), 1);
        assert_eq!(VarInt::byte_size(128), 2);
        // Overflow: 6 bytes with continuation bit
        let mut s: &[u8] = &[0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert!(matches!(VarInt::decode(&mut s), Err(DecodeError::VarIntTooBig)));
    }

    #[test]
    fn varlong_edges() {
        for v in [0i64, 127, i64::MAX, -1, i64::MIN] {
            roundtrip(VarLong(v));
        }
    }

    #[test]
    fn string_limits() {
        roundtrip("hello".to_string());
        // > 3*max bytes rejected before reading
        let mut buf = Vec::new();
        VarInt(20).encode(&mut buf);
        let mut s: &[u8] = &buf;
        assert!(matches!(read_utf8(&mut s, 4), Err(DecodeError::StringBytesTooLong { .. })));
    }

    #[test]
    fn string_write_truncates_on_character_boundaries() {
        for (value, max, expected) in [("abéx", 3, "abé"), ("🙂🙂🙂", 3, "🙂🙂"), ("🙂", 0, "")] {
            let mut wire = Vec::new();
            write_utf8(&mut wire, value, max);
            let mut r = wire.as_slice();
            assert_eq!(read_utf8(&mut r, max).unwrap(), expected);
            assert!(r.is_empty());
        }
    }

    #[test]
    fn long_array_checks_both_limits() {
        let mut wire = Vec::new();
        write_long_array(&mut wire, &[1, 2]);
        assert_eq!(read_long_array(&mut wire.as_slice(), 2).unwrap(), [1, 2]);
        assert!(matches!(
            read_long_array(&mut wire.as_slice(), 1),
            Err(DecodeError::TooManyElements(2, 1)),
        ));
        assert!(matches!(
            read_long_array(&mut &wire[..9], 2),
            Err(DecodeError::TooManyElements(2, 1)),
        ));
    }

    #[test]
    fn block_pos_packing() {
        for (x, y, z) in [(0, 0, 0), (1, 2, 3), (-1, -64, -1), (30000000, 2031, -30000000), (-33554432, -2048, -33554432)] {
            let p = BlockPos { x, y, z };
            let mut buf = Vec::new();
            p.encode(&mut buf);
            let mut s: &[u8] = &buf;
            let q = BlockPos::decode(&mut s).unwrap();
            assert_eq!(p, q);
        }
        // Vanilla example: BlockPos(1, 2, 3) -> long bits
        let v = block_pos_as_long(1, 2, 3);
        let back = block_pos_from_long(v);
        assert_eq!((back.x, back.y, back.z), (1, 2, 3));
    }

    #[test]
    fn lp_vec3() {
        // Zero encodes as a single 0 byte.
        let mut buf = Vec::new();
        LpVec3(Vec3::default()).encode(&mut buf);
        assert_eq!(buf, [0]);
        let mut s: &[u8] = &buf;
        assert_eq!(LpVec3::decode(&mut s).unwrap().0, Vec3::default());
        // Small value round-trips approximately (lossy format).
        let mut buf = Vec::new();
        let v = Vec3 { x: 0.25, y: -0.5, z: 0.125 };
        LpVec3(v).encode(&mut buf);
        let mut s: &[u8] = &buf;
        let d = LpVec3::decode(&mut s).unwrap().0;
        assert!((d.x - v.x).abs() < 1e-4);
        assert!((d.y - v.y).abs() < 1e-4);
        assert!((d.z - v.z).abs() < 1e-4);
    }

    #[test]
    fn bitset_io() {
        let mut b = BitSet::new();
        b.set(0);
        b.set(63);
        b.set(70);
        let mut buf = Vec::new();
        b.encode(&mut buf);
        let mut s: &[u8] = &buf;
        let d = BitSet::decode(&mut s).unwrap();
        assert!(d.get(0) && d.get(63) && d.get(70) && !d.get(1));
        let mut fbuf = Vec::new();
        write_fixed_bitset(&mut fbuf, &b, 128);
        assert_eq!(fbuf.len(), 16);
        let mut s: &[u8] = &fbuf;
        let fb = read_fixed_bitset(&mut s, 128).unwrap();
        assert!(fb.get(70));
    }

    /// Every element of a wire list occupies at least one byte, so a count above the bytes left is malformed. A
    /// zero-width element used to decode a count of 2^24 by spinning the loop with no input consumed.
    #[test]
    fn list_count_above_remaining_bytes_is_refused() {
        #[derive(Debug)]
        struct ZeroWidth;
        impl<'a> Decode<'a> for ZeroWidth {
            fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
                Ok(ZeroWidth)
            }
        }
        let mut wire = Vec::new();
        VarInt(1 << 24).encode(&mut wire);
        let mut r: &[u8] = &wire;
        assert!(<Vec<ZeroWidth>>::decode(&mut r).is_err());
    }
}
