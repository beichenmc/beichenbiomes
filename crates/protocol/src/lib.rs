//! `mc-protocol` — Minecraft 26.3 (protocol 777) wire format.
//!
//! Ports the codec layer of `net.minecraft.network` (VarInt/VarLong, UTF-8
//! strings, packed positions, NBT, text components) plus the packet structs
//! for the handshake, status, login, configuration and play states.
//! Wire formats are ported from `vanilla-reference` and cited
//! inline.
//!
//! No encryption or authentication: the server runs offline-mode behind a
//! proxy. No compression *encryption*; zlib packet compression per
//! `ClientboundLoginCompressionPacket` is supported by [`codec`].

pub mod codec;
mod adventure_predicate;
pub mod dialog;
pub mod item;
pub mod metadata;
pub mod nbt_helpers;
pub mod packets;
pub mod text;
mod types;

pub use codec::{encode_frame, FrameDecoder};
pub use item::{DataComponent, DataComponentPatch, HashedPatchMap, HashedStack, ItemStack, Slot};
pub use metadata::{EntityDataItem, EntityDataValue};
pub use text::{ClickEvent, HoverEvent, Style, Text, TextColor, TextContent};
pub use types::*;


use thiserror::Error;

/// Error returned by [`Decode`] implementations and frame/packet decoding.
/// Analogous to Netty's `DecoderException`/`EncoderException` but unified.
#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("buffer underrun: needed {needed} bytes, only {remaining} remaining")]
    UnexpectedEof { needed: usize, remaining: usize },
    #[error("VarInt too big (more than 5 bytes)")]
    VarIntTooBig,
    #[error("VarLong too big (more than 10 bytes)")]
    VarLongTooBig,
    #[error("string too long: {length} chars exceeds maximum {max}")]
    StringTooLong { length: usize, max: usize },
    #[error("encoded string too long: {length} bytes exceeds maximum {max}")]
    StringBytesTooLong { length: usize, max: usize },
    #[error("invalid UTF-8 in string field")]
    InvalidUtf8(#[from] std::str::Utf8Error),
    #[error("invalid identifier: {0}")]
    InvalidIdentifier(String),
    #[error("invalid enum id {id} for {what}")]
    InvalidEnum { what: &'static str, id: i32 },
    #[error("collection size {0} exceeds limit {1}")]
    TooManyElements(usize, usize),
    #[error("{len} elements exceeded max size of: {max}")]
    InvalidLength { len: i32, max: i32 },
    #[error("NBT error: {0}")]
    Nbt(String),
    #[error("invalid NBT root tag for field: expected {expected}, found {found}")]
    BadNbtRoot { expected: &'static str, found: String },
    #[error("frame length {0} exceeds maximum {1}")]
    FrameTooLong(u64, u64),
    #[error("frame length prefix wider than three bytes (frames are under 2 MiB)")]
    FrameLengthTooWide,
    #[error("badly compressed packet: declared size {declared} below threshold {threshold}")]
    BelowCompressionThreshold { declared: usize, threshold: usize },
    #[error("badly compressed packet: inflated to {actual} bytes but declared {declared}")]
    InflatedSizeMismatch { declared: usize, actual: usize },
    #[error("zlib decompression failed: {0}")]
    Zlib(String),
    #[error("unknown packet id {0:#04x} in {1}")]
    UnknownPacket(i32, &'static str),
    #[error("unknown data component id {0}")]
    UnknownComponent(i32),
    #[error("data component {0} cannot be represented by this server")]
    UnsupportedComponent(i32),
    #[error("data component {0} cannot be represented by this server (its value was read in full)")]
    SkippedComponent(i32),
    #[error("unknown entity data serializer id {0}")]
    UnknownSerializer(u8),
    #[error("unknown particle type id {0}")]
    UnknownParticle(i32),
    #[error("unknown position source type id {0}")]
    UnknownPositionSource(i32),
    #[error("trailing {0} bytes after packet body")]
    TrailingBytes(usize),
    #[error("{0}")]
    Other(String),
}

/// Serializable onto the wire. `Encode` is used for clientbound packet bodies
/// and field types. `id` is *not* written by `encode` — packet ids are
/// prefixed separately when framing (see `codec::encode_frame`).
pub trait Encode {
    fn encode(&self, out: &mut Vec<u8>);
}

/// Deserializable from the wire. `decode` advances `r` past the field.
pub trait Decode<'a>: Sized {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError>;
}

/// Encode `v` at the head of `out` — opposite order of writes for tuples used
/// nowhere; kept simple.
pub fn encode_to_vec<T: Encode + ?Sized>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    v.encode(&mut out);
    out
}

/// Take `n` bytes from `r` or fail with [`DecodeError::UnexpectedEof`].
#[inline]
pub fn take<'a>(r: &mut &'a [u8], n: usize) -> Result<&'a [u8], DecodeError> {
    if r.len() < n {
        return Err(DecodeError::UnexpectedEof { needed: n, remaining: r.len() });
    }
    let (head, tail) = r.split_at(n);
    *r = tail;
    Ok(head)
}

/// Vanilla's maximum initial collection capacity before any element is read.
/// `ByteBufCodecs.collection` (`ByteBufCodecs`).
pub(crate) const MAX_INITIAL_LIST_CAPACITY: usize = 65_536;

/// Per-thread nesting budget for recursive decoders: a hostile packet fails
/// with a decode error instead of overflowing the stack.
pub(crate) struct NestGuard(&'static std::thread::LocalKey<std::cell::Cell<u32>>);

impl NestGuard {
    /// Open one more nesting level of `key`, failing once `max` levels are open.
    pub(crate) fn enter(
        key: &'static std::thread::LocalKey<std::cell::Cell<u32>>,
        max: u32,
        what: &str,
    ) -> Result<Self, DecodeError> {
        let depth = key.with(std::cell::Cell::get);
        if depth >= max {
            return Err(DecodeError::Other(format!("{what} nested deeper than {max} levels")));
        }
        key.with(|d| d.set(depth + 1));
        Ok(NestGuard(key))
    }
}

impl Drop for NestGuard {
    fn drop(&mut self) {
        self.0.with(|d| d.set(d.get() - 1));
    }
}

/// A packet id (the VarInt at the head of every packet body, per
/// `net.minecraft.network.PacketDecoder`).
pub type PacketId = i32;
