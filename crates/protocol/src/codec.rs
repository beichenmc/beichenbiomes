//! Frame codec: `VarInt packetLength | VarInt dataLength? | packetData`.
//! Ports `net.minecraft.network.Varint21FrameDecoder`,
//! `Varint21LengthFieldPrepender`, `CompressionDecoder` and
//! `CompressionEncoder`. No encryption — offline mode behind a proxy.

use bytes::{Buf, Bytes, BytesMut};
use flate2::{Decompress, FlushDecompress, Status};
use std::sync::atomic::{AtomicU8, Ordering};

use crate::{Decode, DecodeError, Encode, VarInt};

/// `CompressionDecoder.MAXIMUM_UNCOMPRESSED_LENGTH` — 8 MiB.
pub const MAX_UNCOMPRESSED_LENGTH: usize = 8_388_608;
/// `Varint21FrameDecoder.MAX_VARINT21_BYTES = 3` (`Varint21FrameDecoder`): a frame's length prefix is at most
/// three bytes, so a wire frame is under 2^21 bytes, which is also the largest value three bytes hold. The 8 MiB
/// inflated cap (`MAX_UNCOMPRESSED_LENGTH`) applies after decompression.
pub const MAX_FRAME_LENGTH: usize = (1 << 21) - 1;
/// Environment variable read once to pick the wire zlib level (`0..=9`).
pub const WIRE_ZLIB_LEVEL_ENV: &str = "BEICHEN_WIRE_ZLIB_LEVEL";
/// Wire zlib level used when neither [`set_wire_zlib_level`] nor
/// [`WIRE_ZLIB_LEVEL_ENV`] names one. Every client inflates every level, so
/// the level is a pure server-CPU vs. bandwidth trade. OPT-10 ABBA
/// (`crates/world/examples/zlib_bench.rs`, vs level 6): level 2 is -24% to -40%
/// CPU for +2% to +8% wire bytes; level 1 is -61% to -78% CPU but +9% to +29%
/// bytes. Level 6 was the old behaviour (`Compression::default()`).
pub const DEFAULT_WIRE_ZLIB_LEVEL: u32 = 2;
const LEVEL_UNSET: u8 = u8::MAX;
static WIRE_ZLIB_LEVEL: AtomicU8 = AtomicU8::new(LEVEL_UNSET);

/// Parse a zlib level string (`0..=9`); anything else is `None`.
pub fn parse_zlib_level(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok().filter(|l| *l <= 9)
}

/// The zlib level the outbound compressor uses. First call resolves
/// [`WIRE_ZLIB_LEVEL_ENV`] (invalid values fall back to the default); later
/// calls are one relaxed atomic load.
#[inline]
pub fn wire_zlib_level() -> u32 {
    let v = WIRE_ZLIB_LEVEL.load(Ordering::Relaxed);
    if v != LEVEL_UNSET {
        return u32::from(v);
    }
    let l = std::env::var(WIRE_ZLIB_LEVEL_ENV)
        .ok()
        .and_then(|s| parse_zlib_level(&s))
        .unwrap_or(DEFAULT_WIRE_ZLIB_LEVEL);
    WIRE_ZLIB_LEVEL.store(l as u8, Ordering::Relaxed);
    l
}

/// Override the wire zlib level (clamped to `9`). Takes effect on each
/// compressor's next frame; frames already encoded are unchanged. Safe at any
/// time: every client inflates every level.
pub fn set_wire_zlib_level(level: u32) {
    WIRE_ZLIB_LEVEL.store(level.min(9) as u8, Ordering::Relaxed);
}

/// A whole-buffer `libdeflater` zlib compressor that follows [`wire_zlib_level`]:
/// rebuilds only when the configured level changes, producing standard RFC 1950
/// zlib output identical to a fresh compressor at that level.
#[cfg(not(target_arch = "wasm32"))]
struct WireCompress {
    inner: libdeflater::Compressor,
    level: u32,
}

#[cfg(not(target_arch = "wasm32"))]
impl WireCompress {
    fn new() -> Self {
        Self::at(wire_zlib_level())
    }

    fn at(level: u32) -> Self {
        let level = level.min(9);
        let lvl = libdeflater::CompressionLvl::new(level as i32)
            .unwrap_or_else(|_| libdeflater::CompressionLvl::default());
        Self { inner: libdeflater::Compressor::new(lvl), level }
    }

    /// The compressor configured to the current wire zlib level.
    #[inline]
    fn prepared(&mut self) -> &mut libdeflater::Compressor {
        self.prepared_at(wire_zlib_level())
    }

    /// [`Self::prepared`] at an explicit level (tests don't touch the global).
    #[inline]
    fn prepared_at(&mut self, want: u32) -> &mut libdeflater::Compressor {
        let want = want.min(9);
        if want != self.level {
            let lvl = libdeflater::CompressionLvl::new(want as i32)
                .unwrap_or_else(|_| libdeflater::CompressionLvl::default());
            self.inner = libdeflater::Compressor::new(lvl);
            self.level = want;
        }
        &mut self.inner
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmZlibCompressor {
    level: u32,
}

#[cfg(target_arch = "wasm32")]
impl WasmZlibCompressor {
    #[inline]
    fn zlib_compress_bound(&self, len: usize) -> usize {
        len + (len >> 12) + (len >> 14) + (len >> 25) + 64
    }

    fn zlib_compress(&mut self, data: &[u8], out: &mut [u8]) -> Result<usize, std::io::Error> {
        use std::io::Write;
        let mut enc = flate2::write::ZlibEncoder::new(Vec::with_capacity(out.len().min(data.len() + 64)), flate2::Compression::new(self.level));
        enc.write_all(data)?;
        let res = enc.finish()?;
        if res.len() > out.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "zlib output buffer too small"));
        }
        out[..res.len()].copy_from_slice(&res);
        Ok(res.len())
    }
}

#[cfg(target_arch = "wasm32")]
struct WireCompress {
    inner: WasmZlibCompressor,
}

#[cfg(target_arch = "wasm32")]
impl WireCompress {
    fn new() -> Self {
        Self::at(wire_zlib_level())
    }

    fn at(level: u32) -> Self {
        Self { inner: WasmZlibCompressor { level: level.min(9) } }
    }

    #[inline]
    fn prepared(&mut self) -> &mut WasmZlibCompressor {
        self.prepared_at(wire_zlib_level())
    }

    #[inline]
    fn prepared_at(&mut self, want: u32) -> &mut WasmZlibCompressor {
        self.inner.level = want.min(9);
        &mut self.inner
    }
}

#[inline]
fn write_varint_arr(v: i32, dst: &mut [u8]) -> usize {
    let mut u = v as u32;
    let mut i = 0;
    loop {
        if (u & !0x7f) == 0 {
            dst[i] = u as u8;
            return i + 1;
        }
        dst[i] = ((u & 0x7f) | 0x80) as u8;
        u >>= 7;
        i += 1;
    }
}

// TickPerf: the tick thread frames hundreds of small packets per tick and
// `encode_frame` allocated two temp `Vec`s per call (inner buffer + fresh
// zlib `Compress` context). These thread-local scratch buffers are reused
// across calls (`encode_frame_reuse`); contents are never retained.
thread_local! {
    static FRAME_INNER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::with_capacity(2048));
    static FRAME_COMPRESSED: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::with_capacity(2048));
    static FRAME_COMPRESSOR: std::cell::RefCell<WireCompress> =
        std::cell::RefCell::new(WireCompress::new());
    static FRAME_INFLATER: std::cell::RefCell<Decompress> =
        std::cell::RefCell::new(Decompress::new(true));
    #[cfg(not(target_arch = "wasm32"))]
    static FRAME_DECOMPRESSOR: std::cell::RefCell<libdeflater::Decompressor> =
        std::cell::RefCell::new(libdeflater::Decompressor::new());
}

/// Upper bound on `declared` uncompressed length for the single-shot
/// `libdeflater::Decompressor` fast path. Above this threshold we fall back to
/// incremental `flate2::Decompress` so untrusted peers claiming up to 8 MiB
/// cannot force a large upfront allocation before output is observed.
pub const FAST_INFLATE_MAX_DECLARED: usize = 64 * 1024;

/// Compress `raw` as RFC 1950 zlib at `level` (`0..=9`) using the thread-local
/// `libdeflater` compressor, appending the compressed bytes to `out`.
pub fn zlib_compress_level(raw: &[u8], level: u32, out: &mut Vec<u8>) {
    FRAME_COMPRESSOR.with(|cell| {
        let mut comp = cell.borrow_mut();
        let inner = comp.prepared_at(level);
        let bound = inner.zlib_compress_bound(raw.len());
        let start = out.len();
        out.resize(start + bound, 0);
        let written = inner
            .zlib_compress(raw, &mut out[start..])
            .expect("zlib_compress within compress_bound");
        out.truncate(start + written);
    });
}

/// Fast single-shot RFC 1950 zlib decompression into an exact-size buffer using
/// `libdeflater` (1.5-2.5x faster than streaming zlib-rs). Returns `Ok(actual)`
/// on success or `Err(libdeflater::DecompressionError)` on bad data / overflow.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn zlib_decompress_fast(compressed: &[u8], dst: &mut [u8]) -> Result<usize, libdeflater::DecompressionError> {
    FRAME_DECOMPRESSOR.with(|cell| cell.borrow_mut().zlib_decompress(compressed, dst))
}
/// Incremental decoder for the `VarInt length | body` framing used by both
/// directions after the handshake. When `threshold` is `Some`, each frame body
/// is `VarInt uncompressedLen | data` where `uncompressedLen == 0` means the
/// data was sent uncompressed (`CompressionDecoder`).
pub struct FrameDecoder {
    /// Compression threshold, `None` until `ClientboundLoginCompressionPacket`.
    threshold: Option<usize>,
    /// Active wire frame-length cap (defaults to [`MAX_FRAME_LENGTH`]; tightened
    /// during pre-play phases so unauthenticated peers cannot force multi-MiB reads).
    max_frame_length: usize,
    /// Validate `declared >= threshold` like vanilla's `validateDecompressed`.
    /// The vanilla *server* enables this (it only accepts client packets);
    /// keep it on — a misbehaving client inflating tiny packets is a DoS.
    validate_decompressed: bool,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            threshold: None,
            max_frame_length: MAX_FRAME_LENGTH,
            validate_decompressed: true,
        }
    }

    /// Tighten the wire frame-length cap (clamped to `1..=MAX_FRAME_LENGTH`).
    /// Oversized prefixes are rejected immediately before buffering their body.
    pub fn set_max_frame_length(&mut self, max: usize) {
        self.max_frame_length = max.clamp(1, MAX_FRAME_LENGTH);
    }

    /// Restore the wire frame-length cap to [`MAX_FRAME_LENGTH`].
    pub fn reset_max_frame_length(&mut self) {
        self.max_frame_length = MAX_FRAME_LENGTH;
    }

    /// Activate the compression threshold (`CompressionDecoder.setThreshold`).
    pub fn set_threshold(&mut self, threshold: usize) {
        self.threshold = Some(threshold);
    }

    /// Read as many complete frames as possible from `buf`, draining consumed
    /// bytes. Returns packet bodies (packet id + payload) as raw byte slices
    /// copied out of `buf` — callers dispatch on the leading VarInt.
    pub fn decode(&mut self, buf: &mut BytesMut) -> Result<Vec<BytesMut>, DecodeError> {
        let mut out = Vec::new();
        while let Some(f) = self.decode_one(buf)? {
            out.push(f);
        }
        Ok(out)
    }

    /// Decode at most one complete frame from `buf` (same rules as
    /// `decode`), `Ok(None)` when the length prefix or body is incomplete.
    /// Per-frame decode lets a caller flip `set_threshold` on a
    /// `login_compression` packet before its compressed successor in the
    /// same TCP segment — what vanilla's CompressionDecoder pipeline does.
    pub fn decode_one(&mut self, buf: &mut BytesMut) -> Result<Option<BytesMut>, DecodeError> {
        let Some(frame_len) = try_read_frame_len(buf, self.max_frame_length)? else {
            return Ok(None);
        };
        if frame_len > self.max_frame_length {
            core::hint::cold_path();
            return Err(DecodeError::FrameTooLong(frame_len as u64, self.max_frame_length as u64));
        }
        if buf.len() < frame_len {
            return Ok(None);
        }
        let frame = buf.split_to(frame_len);
        Ok(Some(self.process_frame(frame)?))
    }

    /// Decode a single complete frame body (post length-prefix): applies the
    /// compression transform when `threshold` is set.
    fn process_frame(&mut self, frame: BytesMut) -> Result<BytesMut, DecodeError> {
        match self.threshold {
            None => Ok(frame),
            Some(threshold) => {
                let mut raw: &[u8] = &frame;
                let declared = VarInt::decode(&mut raw)?.0;
                if declared == 0 {
                    // Below threshold: rest is the uncompressed body — advance in-place
                    // so the `BytesMut` keeps its existing allocation (true zero-copy).
                    let consumed = frame.len() - raw.len();
                    let mut frame = frame;
                    frame.advance(consumed);
                    Ok(frame)
                } else {
                    if declared < 0 || declared as usize > MAX_UNCOMPRESSED_LENGTH {
                        core::hint::cold_path();
                        return Err(DecodeError::FrameTooLong(declared as i64 as u64, MAX_UNCOMPRESSED_LENGTH as u64));
                    }
                    if self.validate_decompressed && (declared as usize) < threshold {
                        core::hint::cold_path();
                        return Err(DecodeError::BelowCompressionThreshold { declared: declared as usize, threshold });
                    }
                    self.inflate(raw, declared as usize)
                }
            }
        }
    }

    fn inflate(&mut self, raw: &[u8], declared: usize) -> Result<BytesMut, DecodeError> {
        #[cfg(not(target_arch = "wasm32"))]
        if declared > 0 && declared <= FAST_INFLATE_MAX_DECLARED {
            let mut out = BytesMut::zeroed(declared);
            match zlib_decompress_fast(raw, &mut out) {
                Ok(actual) if actual == declared => return Ok(out),
                Ok(actual) => {
                    core::hint::cold_path();
                    return Err(DecodeError::InflatedSizeMismatch { declared, actual });
                }
                Err(libdeflater::DecompressionError::InsufficientSpace) => {
                    core::hint::cold_path();
                    return Err(DecodeError::InflatedSizeMismatch {
                        declared,
                        actual: declared + 1,
                    });
                }
                Err(e) => {
                    core::hint::cold_path();
                    return Err(DecodeError::Zlib(format!("{e:?}")));
                }
            }
        }
        FRAME_INFLATER.with(|cell| {
            let mut inflater = cell.borrow_mut();
            inflater.reset(true);
            let mut out = BytesMut::new();
            loop {
                let before_out = out.len();
                let before_in = inflater.total_in() as usize;
                // Grow from output we actually observed, never from the peer's
                // claimed size. A one-byte probe at the limit distinguishes the
                // zlib trailer from extra output without growing the buffer.
                let mut probe = [0];
                let dst = if before_out == declared {
                    &mut probe[..]
                } else {
                    out.resize((before_out + before_out.max(4096)).min(declared), 0);
                    &mut out[before_out..]
                };
                let status = inflater
                    .decompress(&raw[before_in..], dst, FlushDecompress::None)
                    .map_err(|e| DecodeError::Zlib(e.to_string()))?;
                let actual = inflater.total_out() as usize;
                if actual > declared || (status == Status::StreamEnd && actual != declared) {
                    core::hint::cold_path();
                    return Err(DecodeError::InflatedSizeMismatch { declared, actual });
                }
                out.truncate(actual);
                if status == Status::StreamEnd {
                    return Ok(out);
                }
                if actual == before_out && inflater.total_in() as usize == before_in {
                    core::hint::cold_path();
                    return Err(if actual != declared {
                        DecodeError::InflatedSizeMismatch { declared, actual }
                    } else {
                        DecodeError::Zlib("incomplete zlib stream".into())
                    });
                }
            }
        })
    }

    /// Encode one frame body (`VarInt packetId` + payload, produced by
    /// `Encode::encode`) into `out`, applying the compression transform when
    /// `threshold` is set — `net.minecraft.network.CompressionEncoder`. Reuses
    /// a thread-local zlib compressor so encoding a stream of outbound packets
    /// doesn't allocate a zlib context per connection or per packet.
    pub fn encode(&mut self, body: &[u8], out: &mut Vec<u8>) -> Result<(), DecodeError> {
        FRAME_COMPRESSOR.with(|cell| {
            let mut compressor = cell.borrow_mut();
            encode_frame_body(body, self.threshold, &mut compressor, wire_zlib_level(), out)
        })
    }
}

/// Peek at `buf` for a complete frame: read the length prefix without consuming it, and wait until the whole frame body
/// is buffered. The prefix is at most three bytes (`Varint21FrameDecoder.copyVarint`); a wider one — or one
/// exceeding `max_frame_len` — is refused before any body is buffered.
fn try_read_frame_len(buf: &mut BytesMut, max_frame_len: usize) -> Result<Option<usize>, DecodeError> {
    let mut len = 0usize;
    for i in 0..3 {
        let Some(&b) = buf.get(i) else {
            return Ok(None); // need more bytes
        };
        len |= usize::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            if len > max_frame_len {
                core::hint::cold_path();
                return Err(DecodeError::FrameTooLong(len as u64, max_frame_len as u64));
            }
            let header = i + 1;
            if buf.len() < header + len {
                return Ok(None); // wait for more data; the prefix stays buffered
            }
            buf.advance(header);
            return Ok(Some(len));
        }
    }
    core::hint::cold_path();
    Err(DecodeError::FrameLengthTooWide)
}

/// Encode one frame: `VarInt len | VarInt dataLen | data`. `dataLen == 0`
/// means "sent uncompressed" when compression is active.
/// `net.minecraft.network.CompressionEncoder`.
///
/// An oversized packet appends nothing: neither vanilla limit can be
/// represented on the wire. Callers that queue the resulting empty `Bytes`
/// treat it as the encoder exception (`Connection.exceptionCaught`) and
/// disconnect instead of sending an invalid frame.
pub fn encode_frame(id: i32, body: &[u8], threshold: Option<usize>, out: &mut Vec<u8>) {
    let id_len = VarInt::byte_size(id);
    let inner_len = id_len + body.len();
    match threshold {
        None => {
            if inner_len > MAX_FRAME_LENGTH {
                return;
            }
            VarInt(inner_len as i32).encode(out);
            VarInt(id).encode(out);
            out.extend_from_slice(body);
        }
        Some(t) if inner_len < t => {
            // Below threshold: `dataLen = 0` + id + body, written directly to `out`
            // without an intermediate `FRAME_INNER` copy.
            if inner_len + 1 > MAX_FRAME_LENGTH {
                return;
            }
            VarInt((inner_len + 1) as i32).encode(out);
            out.push(0);
            VarInt(id).encode(out);
            out.extend_from_slice(body);
        }
        Some(_) => {
            FRAME_INNER.with(|cell| {
                let mut inner = cell.borrow_mut();
                inner.clear();
                VarInt(id).encode(&mut inner);
                inner.extend_from_slice(body);
                encode_frame_compressed(&inner, out);
            });
        }
    }
}

/// Above-threshold path of `encode_frame`: whole-buffer `libdeflater` RFC 1950
/// zlib compression using thread-local scratch + compressor. Leaves `out`
/// untouched when either vanilla limit rejects the packet.
fn encode_frame_compressed(body: &[u8], out: &mut Vec<u8>) {
    if body.len() > MAX_UNCOMPRESSED_LENGTH {
        return;
    }
    let mut compressed: Vec<u8> = FRAME_COMPRESSED.with(|cbuf| {
        std::mem::replace(&mut *cbuf.borrow_mut(), Vec::new())
    });
    let written = FRAME_COMPRESSOR.with(|cctx| {
        let mut compressor = cctx.borrow_mut();
        let comp = compressor.prepared();
        let bound = comp.zlib_compress_bound(body.len());
        if compressed.len() < bound {
            compressed.resize(bound, 0);
        }
        comp.zlib_compress(body, &mut compressed[..bound])
            .expect("libdeflater zlib compress")
    });
    let data_len = VarInt::byte_size(body.len() as i32);
    if data_len + written <= MAX_FRAME_LENGTH {
        VarInt((data_len + written) as i32).encode(out);
        VarInt(body.len() as i32).encode(out);
        out.extend_from_slice(&compressed[..written]);
    }
    compressed.clear();
    if compressed.capacity() > 128 * 1024 {
        compressed = Vec::with_capacity(4096);
    }
    FRAME_COMPRESSED.with(|cbuf| {
        *cbuf.borrow_mut() = compressed;
    });
}

/// Shared encode used by `encode_frame` and `FrameDecoder::encode` (which
/// reuses its compressor).
fn encode_frame_body(
    body: &[u8],
    threshold: Option<usize>,
    compressor: &mut WireCompress,
    level: u32,
    out: &mut Vec<u8>,
) -> Result<(), DecodeError> {
    match threshold {
        None => {
            if body.len() > MAX_FRAME_LENGTH {
                return Err(DecodeError::FrameTooLong(body.len() as u64, MAX_FRAME_LENGTH as u64));
            }
            VarInt(body.len() as i32).encode(out);
            out.extend_from_slice(body);
        }
        Some(threshold) if body.len() < threshold => {
            // Uncompressed: `dataLen = 0` + body, encoded inline (no temp).
            if body.len() + 1 > MAX_FRAME_LENGTH {
                return Err(DecodeError::FrameTooLong((body.len() + 1) as u64, MAX_FRAME_LENGTH as u64));
            }
            VarInt((body.len() + 1) as i32).encode(out);
            out.push(0);
            out.extend_from_slice(body);
        }
        Some(_) => {
            if body.len() > MAX_UNCOMPRESSED_LENGTH {
                return Err(DecodeError::FrameTooLong(body.len() as u64, MAX_UNCOMPRESSED_LENGTH as u64));
            }
            let comp = compressor.prepared_at(level);
            let bound = comp.zlib_compress_bound(body.len());
            let mut compressed: Vec<u8> = FRAME_COMPRESSED.with(|cbuf| {
                std::mem::replace(&mut *cbuf.borrow_mut(), Vec::new())
            });
            if compressed.len() < bound {
                compressed.resize(bound, 0);
            }
            let res = comp
                .zlib_compress(body, &mut compressed[..bound])
                .map_err(|e| DecodeError::Zlib(format!("{e:?}")));
            let written = match res {
                Ok(n) => n,
                Err(e) => {
                    compressed.clear();
                    FRAME_COMPRESSED.with(|cbuf| *cbuf.borrow_mut() = compressed);
                    return Err(e);
                }
            };
            let data_len = VarInt::byte_size(body.len() as i32);
            let frame_len = data_len + written;
            if frame_len > MAX_FRAME_LENGTH {
                compressed.clear();
                if compressed.capacity() > 128 * 1024 {
                    compressed = Vec::with_capacity(4096);
                }
                FRAME_COMPRESSED.with(|cbuf| *cbuf.borrow_mut() = compressed);
                return Err(DecodeError::FrameTooLong(
                    frame_len as u64,
                    MAX_FRAME_LENGTH as u64,
                ));
            }
            VarInt(frame_len as i32).encode(out);
            VarInt(body.len() as i32).encode(out);
            out.extend_from_slice(&compressed[..written]);
            compressed.clear();
            if compressed.capacity() > 128 * 1024 {
                compressed = Vec::with_capacity(4096);
            }
            FRAME_COMPRESSED.with(|cbuf| *cbuf.borrow_mut() = compressed);
        }
    }
    Ok(())
}

/// Frame `body` into an owned `Bytes` directly with a single allocation (no
/// intermediate `out: Vec<u8>` copy). Small compressed bodies write directly
/// into a `BytesMut` with 8 reserved prefix bytes (0 copies); larger bodies
/// (e.g. cached chunk frames) compress through thread-local scratch so the
/// returned `Bytes` owns an exact-sized buffer with zero slack RSS.
fn encode_frame_body_to_bytes(
    body: &[u8],
    threshold: Option<usize>,
    compressor: &mut WireCompress,
    level: u32,
) -> Bytes {
    let mut hdr = [0u8; 8];
    match threshold {
        None => {
            if body.len() > MAX_FRAME_LENGTH {
                return Bytes::new();
            }
            let hlen = write_varint_arr(body.len() as i32, &mut hdr);
            let mut buf = BytesMut::with_capacity(hlen + body.len());
            buf.extend_from_slice(&hdr[..hlen]);
            buf.extend_from_slice(body);
            buf.freeze()
        }
        Some(t) if body.len() < t => {
            let frame_len = body.len() + 1;
            if frame_len > MAX_FRAME_LENGTH {
                return Bytes::new();
            }
            let hlen = write_varint_arr(frame_len as i32, &mut hdr);
            let mut buf = BytesMut::with_capacity(hlen + 1 + body.len());
            buf.extend_from_slice(&hdr[..hlen]);
            buf.extend_from_slice(&[0u8]);
            buf.extend_from_slice(body);
            buf.freeze()
        }
        Some(_) => {
            if body.len() > MAX_UNCOMPRESSED_LENGTH {
                return Bytes::new();
            }
            let comp = compressor.prepared_at(level);
            let bound = comp.zlib_compress_bound(body.len());
            if bound <= 4096 {
                const PREFIX: usize = 8; // max 3 (frame_len) + 4 (uncompressed_len) = 7
                let mut buf = BytesMut::with_capacity(PREFIX + bound);
                buf.resize(PREFIX + bound, 0);
                let Ok(written) = comp.zlib_compress(body, &mut buf[PREFIX..]) else {
                    return Bytes::new();
                };
                let data_len = VarInt::byte_size(body.len() as i32);
                let frame_len = data_len + written;
                if frame_len > MAX_FRAME_LENGTH {
                    return Bytes::new();
                }
                let mut hlen = write_varint_arr(frame_len as i32, &mut hdr);
                hlen += write_varint_arr(body.len() as i32, &mut hdr[hlen..]);
                let start = PREFIX - hlen;
                buf[start..PREFIX].copy_from_slice(&hdr[..hlen]);
                buf.truncate(PREFIX + written);
                buf.advance(start);
                buf.freeze()
            } else {
                let mut compressed: Vec<u8> = FRAME_COMPRESSED.with(|cbuf| {
                    std::mem::replace(&mut *cbuf.borrow_mut(), Vec::new())
                });
                if compressed.len() < bound {
                    compressed.resize(bound, 0);
                }
                let out = match comp.zlib_compress(body, &mut compressed[..bound]) {
                    Ok(written) => {
                        let data_len = VarInt::byte_size(body.len() as i32);
                        let frame_len = data_len + written;
                        if frame_len > MAX_FRAME_LENGTH {
                            Bytes::new()
                        } else {
                            let mut hlen = write_varint_arr(frame_len as i32, &mut hdr);
                            hlen += write_varint_arr(body.len() as i32, &mut hdr[hlen..]);
                            let mut buf = BytesMut::with_capacity(hlen + written);
                            buf.extend_from_slice(&hdr[..hlen]);
                            buf.extend_from_slice(&compressed[..written]);
                            buf.freeze()
                        }
                    }
                    Err(_) => Bytes::new(),
                };
                compressed.clear();
                if compressed.capacity() > 128 * 1024 {
                    compressed = Vec::with_capacity(4096);
                }
                FRAME_COMPRESSED.with(|cbuf| *cbuf.borrow_mut() = compressed);
                out
            }
        }
    }
}

/// Frame an already-assembled packet payload (`VarInt id | fields...`) with
/// a fresh zlib context. Used by the chunk framed-packet cache, which lives
/// in `mc-world` (no access to the tick thread's scratch) and frames at most
/// once per (chunk, threshold). Hot per-tick small packets keep using
/// `encode_frame` (thread-local scratch + reused compressor).
pub fn encode_frame_body_raw(body: &[u8], threshold: Option<usize>, out: &mut Vec<u8>) {
    let mut compressor = WireCompress::new();
    // In-memory deflate cannot fail; `FrameTooLong` still leaves `out` empty
    // (the caller's disconnect sentinel, see [`encode_frame`]).
    let _ = encode_frame_body(body, threshold, &mut compressor, wire_zlib_level(), out);
}

/// A zlib context reused across frames. [`encode_frame_body`] resets it before
/// every compressed body, so each frame's bytes equal [`encode_frame_body_raw`]'s
/// (a fresh context) while the deflate state is allocated once per owner.
pub struct FrameCompressor(WireCompress);

impl Default for FrameCompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameCompressor {
    pub fn new() -> Self {
        Self(WireCompress::new())
    }

    /// Frame `body` for `threshold` into `out`, as [`encode_frame_body_raw`] does.
    pub fn encode(&mut self, body: &[u8], threshold: Option<usize>, out: &mut Vec<u8>) {
        // Infallible for in-memory deflate: the context is reset before use.
        let _ = encode_frame_body(body, threshold, &mut self.0, wire_zlib_level(), out);
    }

    /// Frame `body` for `threshold` directly into an owned `Bytes` (single allocation,
    /// zero intermediate `out: Vec<u8>` copy). Returns empty `Bytes` if oversized.
    pub fn encode_to_bytes(&mut self, body: &[u8], threshold: Option<usize>) -> Bytes {
        encode_frame_body_to_bytes(body, threshold, &mut self.0, wire_zlib_level())
    }
}

/// Peek the VarInt packet ID of an already-framed packet without full allocation.
/// Handles both uncompressed (`compressed = false`) and threshold-compressed frames.
pub fn peek_frame_packet_id(mut frame: &[u8], compressed: bool) -> Option<i32> {
    let _pkt_len = VarInt::decode(&mut frame).ok()?.0;
    if !compressed {
        return VarInt::decode(&mut frame).ok().map(|v| v.0);
    }
    let data_len = VarInt::decode(&mut frame).ok()?.0;
    if data_len == 0 {
        return VarInt::decode(&mut frame).ok().map(|v| v.0);
    }
    let mut out = [0u8; 8];
    let mut dec = Decompress::new(true);
    let _ = dec.decompress(frame, &mut out, FlushDecompress::None);
    let n = (dec.total_out() as usize).min(out.len());
    let mut slice = &out[..n];
    VarInt::decode(&mut slice).ok().map(|v| v.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::BytesMut;

    fn frame_uncompressed(id: i32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_frame(id, body, None, &mut out);
        out
    }

    #[test]
    fn plain_roundtrip() {
        let bytes = frame_uncompressed(0x42, &[1, 2, 3, 4]);
        // length(5)=0x05? body = VarInt(0x42)|data = 5 bytes total
        assert_eq!(bytes[0], 5);
        let mut buf = BytesMut::from(&bytes[..]);
        let mut dec = FrameDecoder::new();
        let frames = dec.decode(&mut buf).unwrap();
        assert_eq!(frames.len(), 1);
        let mut body: &[u8] = &frames[0];
        assert_eq!(VarInt::decode(&mut body).unwrap().0, 0x42);
        assert_eq!(body, &[1, 2, 3, 4]);
    }

    #[test]
    fn incremental_feed() {
        let mut wire = frame_uncompressed(0x01, &[9; 100]);
        wire.extend_from_slice(&frame_uncompressed(0x02, &[]));
        let mut buf = BytesMut::new();
        let mut dec = FrameDecoder::new();
        // Feed byte-by-byte; expect exactly two frames total.
        let mut frames = Vec::new();
        for chunk in wire.chunks(7) {
            buf.extend_from_slice(chunk);
            frames.extend(dec.decode(&mut buf).unwrap());
        }
        assert_eq!(frames.len(), 2);
    }

    #[test]
    fn compressed_roundtrip() {
        let mut dec = FrameDecoder::new();
        dec.set_threshold(16);
        // Small body under threshold -> dataLen 0 passthrough.
        let mut wire = Vec::new();
        encode_frame(0x10, &[1, 2], Some(16), &mut wire);
        // Bigger body over threshold -> actually deflated.
        let big = vec![7u8; 500];
        encode_frame(0x11, &big, Some(16), &mut wire);
        let mut buf = BytesMut::from(&wire[..]);
        let frames = dec.decode(&mut buf).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), 1 + 2); // varint id + 2 bytes
        assert_eq!(frames[1].len(), 1 + 500);
    }

    #[test]
    fn compressed_output_crosses_growth_boundaries() {
        let body = vec![9; 16_384];
        let mut wire = Vec::new();
        encode_frame(1, &body, Some(16), &mut wire);
        let mut dec = FrameDecoder::new();
        dec.set_threshold(16);
        let decoded = dec.decode_one(&mut BytesMut::from(wire.as_slice())).unwrap().unwrap();
        assert_eq!(decoded[0], 1);
        assert_eq!(&decoded[1..], body.as_slice());
    }

    #[test]
    fn zlib_level_parse_bounds() {
        assert_eq!(parse_zlib_level("2"), Some(2));
        assert_eq!(parse_zlib_level(" 9\n"), Some(9));
        assert_eq!(parse_zlib_level("0"), Some(0));
        assert_eq!(parse_zlib_level("10"), None);
        assert_eq!(parse_zlib_level("-1"), None);
        assert_eq!(parse_zlib_level("fast"), None);
    }

    /// One compressor re-levelled between frames must produce exactly the
    /// bytes of a fresh `Compress` at that level, and every level must
    /// round-trip through the frame decoder.
    #[test]
    fn wire_compress_follows_level_and_matches_fresh() {
        let body: Vec<u8> = (0..6000u32).map(|i| ((i * 31) % 97) as u8 ^ (i >> 5) as u8).collect();
        let mut reused = WireCompress::new();
        let mut sizes = Vec::new();
        for level in [6u32, 1, 2, 3, 9, 1, 6, 0] {
            let mut got = Vec::new();
            encode_frame_body(&body, Some(256), &mut reused, level, &mut got).unwrap();
            let mut fresh = WireCompress::at(level);
            let mut want = Vec::new();
            encode_frame_body(&body, Some(256), &mut fresh, level, &mut want).unwrap();
            assert_eq!(got, want, "level {level}: reused != fresh");
            let mut dec = FrameDecoder::new();
            dec.set_threshold(256);
            let mut buf = BytesMut::from(&got[..]);
            let out = dec.decode_one(&mut buf).unwrap().unwrap();
            assert_eq!(&out[..], &body[..], "level {level} round-trip");
            sizes.push((level, got.len()));
        }
        let len_of = |l: u32| sizes.iter().find(|(x, _)| *x == l).unwrap().1;
        assert!(len_of(1) >= len_of(6), "level 1 should not beat level 6: {sizes:?}");
        assert!(len_of(0) > len_of(6), "level 0 stores: {sizes:?}");
    }

    #[test]
    fn inflate_rejects_underreported_output() {
        use std::io::Write;

        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(b"word").unwrap();
        let compressed = zlib.finish().unwrap();
        let mut dec = FrameDecoder::new();
        assert!(matches!(
            dec.inflate(&compressed, 3),
            Err(DecodeError::InflatedSizeMismatch { declared: 3, actual: 4 }),
        ));
    }

    #[test]
    fn compressed_below_threshold_rejected() {
        // Craft a frame that declares size below threshold but nonzero.
        let mut inner = Vec::new();
        VarInt(4).encode(&mut inner); // declared = 4 < threshold 16
        inner.extend_from_slice(&[0x78, 0x9c]); // fake zlib data
        let mut wire = Vec::new();
        VarInt(inner.len() as i32).encode(&mut wire);
        wire.extend_from_slice(&inner);
        let mut dec = FrameDecoder::new();
        dec.set_threshold(16);
        let mut buf = BytesMut::from(&wire[..]);
        assert!(matches!(
            dec.decode(&mut buf),
            Err(DecodeError::BelowCompressionThreshold { .. })
        ));
    }

    /// Vanilla's `Varint21FrameDecoder` reads at most three length bytes (`MAX_VARINT21_BYTES = 3`,
    /// `Varint21FrameDecoder`, `copyVarint` throws "length wider than 21-bit"). A four-byte prefix
    /// (here 2 MiB, `0x80 0x80 0x80 0x01`) is refused before any body is buffered.
    #[test]
    fn four_byte_length_prefix_is_rejected_before_buffering() {
        let mut buf = BytesMut::from(&[0x80u8, 0x80, 0x80, 0x01][..]);
        let mut dec = FrameDecoder::new();
        assert!(dec.decode_one(&mut buf).is_err());
    }

    /// The largest three-byte prefix, 2^21 - 1 (`0xff 0xff 0x7f`), is the wire frame cap: accepted, body pending.
    #[test]
    fn largest_three_byte_length_prefix_waits_for_its_body() {
        let mut buf = BytesMut::from(&[0xffu8, 0xff, 0x7f][..]);
        let mut dec = FrameDecoder::new();
        assert!(matches!(dec.decode_one(&mut buf), Ok(None)));
    }

    /// `Varint21LengthFieldPrepender.encode` refuses a body whose length needs four bytes
    /// (`Varint21LengthFieldPrepender`). The encoder must not append that invalid prefix.
    #[test]
    fn oversized_uncompressed_frame_emits_nothing() {
        let body = vec![0u8; MAX_FRAME_LENGTH];
        let mut out = vec![0xAA];
        encode_frame(1, &body, None, &mut out);
        assert!(out == [0xAA], "an oversized packet emitted {} bytes", out.len());
    }

    #[test]
    fn oversized_compressed_frame_emits_nothing() {
        let mut body = vec![0u8; MAX_FRAME_LENGTH + 1];
        let mut state = 0x9E37_79B9_7F15_09u64;
        for byte in &mut body {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        let mut out = vec![0xAA];
        encode_frame(1, &body, Some(256), &mut out);
        assert!(out == [0xAA], "an oversized compressed packet emitted {} bytes", out.len());
    }

    /// Tightening the per-phase frame cap rejects oversized prefixes on the
    /// header bytes alone, before any body bytes are buffered.
    #[test]
    fn custom_max_frame_length_rejects_before_buffering_body() {
        let mut wire = Vec::new();
        VarInt(65_537).encode(&mut wire);
        let mut buf = BytesMut::from(&wire[..]);
        let mut dec = FrameDecoder::new();
        dec.set_max_frame_length(65_536);
        assert!(matches!(
            dec.decode_one(&mut buf),
            Err(DecodeError::FrameTooLong(65_537, 65_536))
        ));
        dec.reset_max_frame_length();
        assert!(matches!(dec.decode_one(&mut buf), Ok(None)));
    }

    #[test]
    fn encode_to_bytes_matches_encode_and_zero_copy_decode_preserves_payload() {
        let mut fc = FrameCompressor::new();
        for payload in [
            vec![0x11, 1, 2, 3, 4],
            (0..900u32).map(|i| (i * 17) as u8).collect::<Vec<u8>>(),
            (0..20_000u32).map(|i| ((i * 13) ^ (i >> 4)) as u8).collect::<Vec<u8>>(),
        ] {
            for thresh in [None, Some(256)] {
                let mut vec_out = Vec::new();
                fc.encode(&payload, thresh, &mut vec_out);
                let bytes_out = fc.encode_to_bytes(&payload, thresh);
                assert_eq!(&bytes_out[..], &vec_out[..]);

                let mut dec = FrameDecoder::new();
                if let Some(t) = thresh {
                    dec.set_threshold(t);
                }
                let mut bm = BytesMut::from(&bytes_out[..]);
                let decoded = dec.decode_one(&mut bm).unwrap().unwrap();
                assert_eq!(&decoded[..], &payload[..]);
            }
        }
    }
}
