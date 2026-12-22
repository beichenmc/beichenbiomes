//! Anvil region-file I/O (`storage
//! {RegionFile,RegionFileVersion,RegionBitmap}`) and the `ChunkStore`
//! facade the server uses.
//!
//! The store is dimension-scoped: `open` takes the level's
//! `HeightRange` so chunks parse/build at the dimension's section
//! count (the overworld's -64..320, the nether/end's 0..256).
//!
//! Region layout: 8 KiB header (1024 `i32` offsets: `sector << 8 |
//! sector_count`; then 1024 `i32` timestamps), then 4 KiB sectors. Chunk
//! payload: `i32` length (including the version byte), `u8` version/compression
//! id, then the compressed stream. Version ids (RegionFileVersion):
//! 1 gzip, 2 zlib (default), 3 none, 4 lz4-java block stream, 127 custom,
//! `id|128` → payload stored externally in `c.<x>.<z>.mcc` (the 5-byte stub
//! stays in the region file; `.mcc` holds only the raw compressed stream —
//! RegionFile).
//!
//! lz4 (`VERSION_LZ4`) is the `net.jpountz.lz4.LZ4BlockOutputStream` format:
//! per block `LZ4Block` magic (8B), `u8` token (`method | level` — methods
//! 0x10 raw, 0x20 lz4; level encodes `log2(block_size) - 10`), `i32` LE
//! compressed len, `i32` LE original len, `i32` LE xxhash32(original,
//! seed 0x9747b28c); stream ends with an all-zero-length block.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
#[cfg(not(target_arch = "wasm32"))]
use libdeflater::{CompressionLvl, Compressor};
use std::sync::atomic::{AtomicU8, Ordering};
use mc_data::math::ChunkPos;
use rustc_hash::FxHashMap;

use crate::chunk::Chunk;
use crate::nbt_conv::write_chunk_nbt_bytes;

const SECTOR_BYTES: usize = 4096;
const SECTOR_INTS: usize = 1024;
const HEADER_BYTES: usize = 2 * SECTOR_BYTES;
const CHUNK_HEADER_SIZE: usize = 5;
const EXTERNAL_STREAM_FLAG: u8 = 128;
const EXTERNAL_CHUNK_THRESHOLD: usize = 256; // sectors
const LZ4_MAGIC: &[u8; 8] = b"LZ4Block";
const LZ4_HEADER_LEN: usize = 8 + 13;
const LZ4_METHOD_RAW: u8 = 0x10;
const LZ4_METHOD_LZ4: u8 = 0x20;
const LZ4_BLOCK_SIZE_LOG2: u8 = 6; // token level bits: block size = 1 << (10 + level) = 64 KiB
const LZ4_BLOCK_SIZE: usize = 1 << (10 + LZ4_BLOCK_SIZE_LOG2);
const XXHASH_SEED: u32 = 0x9747b28c;

/// Compression the vanilla server writes (`RegionFileVersion.DEFAULT`).
pub const DEFAULT_VERSION: u8 = 2; // zlib

#[derive(Debug, thiserror::Error)]
pub enum AnvilError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad region file: {0}")]
    Corrupt(String),
    /// A region-file header slot or a chunk framing header that cannot be
    /// trusted (truncated file/header, invalid sector claim, bad chunk
    /// length). The on-disk bytes are left untouched; reads and writes of
    /// the affected chunk fail closed instead of treating it as absent.
    #[error("malformed region header: {0}")]
    MalformedHeader(String),
    /// Unknown or custom compression.
    #[error("unsupported region data: {0}")]
    Unsupported(String),
    #[error("chunk DataVersion {0} is newer than supported {supported}", supported = crate::nbt_conv::DATA_VERSION)]
    FutureVersion(i32),
    #[error("invalid stored chunk: {0}")]
    InvalidChunk(String),
    #[error("nbt error: {0}")]
    Nbt(String),
    #[error("chunk parse error: {0}")]
    Chunk(#[from] crate::nbt_conv::ChunkNbtError),
}

impl AnvilError {
    /// The terrain-read failure category this error maps to (see
    /// [`TerrainFailureCategory`]). Decompression failures are reported as
    /// [`Self::Corrupt`], so every remaining [`Self::Io`] here is a real
    /// filesystem error and reads as transient.
    pub fn terrain_category(&self) -> TerrainFailureCategory {
        match self {
            AnvilError::Io(_) => TerrainFailureCategory::TransientIo,
            AnvilError::Corrupt(_) => TerrainFailureCategory::CorruptCompressed,
            AnvilError::MalformedHeader(_) => TerrainFailureCategory::CorruptHeader,
            AnvilError::Unsupported(_) => TerrainFailureCategory::UnsupportedCompression,
            AnvilError::Nbt(_) => TerrainFailureCategory::CorruptNbt,
            AnvilError::Chunk(_) | AnvilError::InvalidChunk(_) => TerrainFailureCategory::CorruptChunk,
            AnvilError::FutureVersion(_) => TerrainFailureCategory::UnsupportedDataVersion,
        }
    }
}

/// Why a stored terrain chunk could not be read, classified for the
/// caller's recovery policy: transient I/O may be retried later, every
/// other category is permanent for the stored bytes (corrupt or from a
/// newer format) and must quarantine the position — never generate over
/// it, never save over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerrainFailureCategory {
    ////filesystem error (open/read/seek); the stored bytes may be fine.
    TransientIo,
    /// The compressed stream does not decode (zlib/gzip/lz4).
    CorruptCompressed,
    /// Region header, header slot, or chunk framing length is malformed.
    CorruptHeader,
    /// The decompressed payload is not valid named NBT.
    CorruptNbt,
    /// The NBT parses but is not a well-formed chunk for this range.
    CorruptChunk,
    /// Unknown or custom compression id.
    UnsupportedCompression,
    /// `DataVersion` newer than this build understands.
    UnsupportedDataVersion,
}

impl TerrainFailureCategory {
    /// Stable machine-readable name for logs/diagnostics.
    pub fn as_str(&self) -> &'static str {
        match self {
            TerrainFailureCategory::TransientIo => "transient-io",
            TerrainFailureCategory::CorruptCompressed => "corrupt-compressed",
            TerrainFailureCategory::CorruptHeader => "corrupt-header",
            TerrainFailureCategory::CorruptNbt => "corrupt-nbt",
            TerrainFailureCategory::CorruptChunk => "corrupt-chunk",
            TerrainFailureCategory::UnsupportedCompression => "unsupported-compression",
            TerrainFailureCategory::UnsupportedDataVersion => "unsupported-data-version",
        }
    }

    /// `true` only for [`Self::TransientIo`]: the stored bytes could not be
    /// examined, so a later read may succeed. A failed *decode* of bytes
    /// that were read is never transient.
    pub fn is_transient(&self) -> bool {
        matches!(self, TerrainFailureCategory::TransientIo)
    }

    /// `true` when the stored bytes themselves are unusable in this
    /// session: the position must be quarantined (no generation, no save).
    pub fn is_permanent(&self) -> bool {
        !self.is_transient()
    }
}

/// A stored terrain chunk that exists but could not be read, with the
/// diagnostic metadata an operator needs to repair it in place
/// (coordinates, category, when it was detected, which file holds it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainFailure {
    pub pos: ChunkPos,
    pub category: TerrainFailureCategory,
    pub detail: String,
    /// The `.mca` region file holding the unreadable entry.
    pub file: PathBuf,
    /// Wall-clock seconds (Unix epoch) when this failure was detected.
    pub detected_unix_seconds: u64,
}

impl TerrainFailure {
    pub fn new(
        pos: ChunkPos,
        category: TerrainFailureCategory,
        detail: impl Into<String>,
        file: PathBuf,
    ) -> Self {
        Self {
            pos,
            category,
            detail: detail.into(),
            file,
            detected_unix_seconds: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        }
    }

    pub fn is_transient(&self) -> bool {
        self.category.is_transient()
    }

    pub fn is_permanent(&self) -> bool {
        self.category.is_permanent()
    }
}

impl std::fmt::Display for TerrainFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} chunk {:?} in {}: {}",
            self.category.as_str(),
            self.pos,
            self.file.display(),
            self.detail
        )
    }
}

/// An existing slot must decode into the chunk it claims to hold. The raw
/// codec's absent-status result is not proof of an absent region slot.
pub fn decode_stored_chunk(bytes: &[u8], range: crate::chunk::HeightRange, pos: ChunkPos) -> Result<Chunk, AnvilError> {
    if let Some(version) = unsupported_data_version(bytes) {
        return Err(AnvilError::FutureVersion(version));
    }
    let chunk = crate::nbt_conv::chunk_from_nbt_bytes(bytes, range)
        .map_err(|e| match e {
            crate::nbt_conv::ChunkDecodeError::Nbt(e) => AnvilError::Nbt(e.to_string()),
            crate::nbt_conv::ChunkDecodeError::Conv(e) => AnvilError::Chunk(e),
        })?
        .ok_or_else(|| AnvilError::InvalidChunk("missing Status".into()))?;
    if chunk.pos != pos {
        return Err(AnvilError::InvalidChunk(format!("slot {pos:?} contains {:?}", chunk.pos)));
    }
    Ok(chunk)
}

/// The stored `DataVersion` when it is newer than this build understands
/// (datafixers rewrite older data only; a newer version's semantics are
/// unknown, so the chunk must fail closed rather than decode by luck).
/// `None` — including unparseable payloads, whose NBT error the caller
/// surfaces — when no newer version is present.
pub fn unsupported_data_version(bytes: &[u8]) -> Option<i32> {
    let [version] = mc_nbt::binary::read_named_fields(bytes, ["DataVersion"]).ok()?;
    match version {
        Some(mc_nbt::Tag::Int(v)) if v > crate::nbt_conv::DATA_VERSION => Some(v),
        _ => None,
    }
}

/// The typed outcome of reading one stored terrain chunk: a clean miss
/// (nothing stored — generation is legitimate) is strictly distinguished
/// from a present-but-unreadable entry ([`Self::Failed`]), which must
/// never be generated over or saved over.
#[derive(Clone)]
pub enum TerrainReadOutcome {
    Loaded(Chunk),
    CleanMiss,
    Failed(TerrainFailure),
}

impl TerrainReadOutcome {
    pub fn is_clean_miss(&self) -> bool {
        matches!(self, TerrainReadOutcome::CleanMiss)
    }
}

/// `RegionBitmap` — first-fit sector allocator over the file's sectors.
#[derive(Default)]
struct RegionBitmap {
    words: Vec<u64>,
}

impl RegionBitmap {
    fn get(&self, i: usize) -> bool {
        self.words
            .get(i / 64)
            .map(|w| w & (1 << (i % 64)) != 0)
            .unwrap_or(false)
    }

    fn set(&mut self, i: usize, v: bool) {
        if i / 64 >= self.words.len() {
            self.words.resize(i / 64 + 1, 0);
        }
        if v {
            self.words[i / 64] |= 1 << (i % 64);
        } else {
            self.words[i / 64] &= !(1 << (i % 64));
        }
    }

    /// `force(position, size)`.
    fn force(&mut self, start: usize, size: usize) {
        for i in start..start + size {
            self.set(i, true);
        }
    }

    /// `free(position, size)`.
    fn free(&mut self, start: usize, size: usize) {
        for i in start..start + size {
            self.set(i, false);
        }
    }

    /// `allocate(size)` — first contiguous run of `size` clear bits, as in
    /// `RegionBitmap.allocate` (`nextClearBit`/`nextSetBit` scan). Past the
    /// last used bit everything is free, so the scan is over after one
    /// extra probe when no gap fits.
    fn allocate(&mut self, size: usize) -> usize {
        // Highest SET bit; everything strictly after it reads clear.
        let top_set = self
            .words
            .iter()
            .rposition(|&w| w != 0)
            .map(|i| i * 64 + (64 - self.words[i].leading_zeros() as usize))
            .unwrap_or(0);
        let mut current = 0usize;
        loop {
            // nextClearBit(current)
            while current <= top_set && self.get(current) {
                current += 1;
            }
            let free_start = current;
            // nextSetBit(free_start); none follows past top_set.
            let mut free_end = free_start;
            while free_end <= top_set && !self.get(free_end) {
                free_end += 1;
            }
            // Past top_set the run extends unboundedly and always fits.
            if free_end > top_set || free_end - free_start >= size {
                self.force(free_start, size);
                return free_start;
            }
            current = free_end + 1;
        }
    }
}

/// Which write stage a test fault targets. Production builds accept the
/// same parameter everywhere and never fail on it (`write_fault` is only
/// ever set under `cfg(test)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteFaultPoint {
    Data,
    Header,
    External,
    ExternalPublish,
    ExternalRollback,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
struct WriteFault {
    point: WriteFaultPoint,
    /// Matching writes to let succeed before the fault fires.
    skip: usize,
    /// How many times the fault fires before it is consumed (double-
    /// failure tests arm `2` so a rollback write fails too).
    remaining: u32,
    message: &'static str,
}

/// A staged external (`.mcc`) stream: written and synced under a temp name,
/// with the previous target hard-linked aside (`backup`) until the
/// publishing header write commits. Rolling the stage back before
/// publication drops the temp file (target untouched); rolling it back
/// after publication (header failure) restores the backup over the target,
/// so the old slot's stream stays byte-identical.
struct ExternalStage {
    target: PathBuf,
    tmp: PathBuf,
    backup: Option<PathBuf>,
    published: bool,
}

/// One planned batch entry. Planning never mutates the in-memory header
/// tables or frees old sectors: `old_*` is the pre-batch slot state, and
/// the tables are committed only after every data run, external
/// publication, and the full-header write succeed.
struct BatchPlanned<'a> {
    idx: usize,
    new_sector: usize,
    sectors_needed: usize,
    old_offset: i32,
    new_timestamp: i32,
    compressed: &'a [u8],
    external: Option<ExternalStage>,
}

/// One `.mca` region file (32x32 chunks).
pub struct RegionFile {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
    external_dir: PathBuf,
    offsets: [i32; SECTOR_INTS],
    timestamps: [i32; SECTOR_INTS],
    /// Keep even invalid words in `offsets` so a whole-header batch write
    /// preserves repair evidence. Never allocate their claimed sectors.
    malformed: [bool; SECTOR_INTS],
    /// Existing entries not yet read through this handle. Check their
    /// framing before a blind overwrite, without scanning payloads at open.
    unchecked: [bool; SECTOR_INTS],
    /// Slots whose last failure rollback itself failed (header-word
    /// restore or published `.mcc` restore): the in-memory tables may no
    /// longer match disk, and a planned new sector may now be referenced
    /// by the on-disk header. Reads and normal writes of such a slot
    /// refuse (transient I/O) — it must not serve the uncommitted chunk,
    /// its planned sectors stay allocated (never reused), and a staged
    /// external backup is preserved — until committed-redo replay
    /// (`prepare_replay_slot`) clears the slot or the handle is dropped
    /// and reopened for redo replay to rewrite it.
    rollback_failed: [bool; SECTOR_INTS],
    used: RegionBitmap,
    /// Compression written on save (always zlib — `RegionFileVersion.DEFAULT`;
    /// the deflate level is [`region_zlib_level`]).
    write_version: u8,
    /// Fixed value for the header timestamp table instead of wall-clock
    /// seconds (`beichen-pregen`'s deterministic export). The table is
    /// write-only in vanilla — `getTimestamp` (`RegionFile`)
    /// stamps it at every write/clear (`RegionFile`) and no
    /// reader consults it — so a fixed value is vanilla-tolerated. `None` is
    /// the live-server behaviour (wall clock, as vanilla).
    fixed_timestamp: Option<i32>,
    /// Deterministic write faults, armed only by tests
    /// (`set_write_fault_for_test`); always empty in production. Keyed by
    /// point so a failure and its rollback (different points) can be
    /// armed simultaneously.
    #[allow(dead_code)]
    write_fault: Vec<WriteFault>,
}

std::thread_local! {
    /// Per-thread reusable buffer holding the 5-byte chunk header + compressed
    /// payload so `RegionFile` handles do not each pin 32 KiB in `RegionCache`.
    static REGION_WRITE_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(Vec::new());
    /// Per-thread reusable buffer for coalescing contiguous sector runs in
    /// [`RegionFile::write_compressed_batch`].
    static REGION_BATCH_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(Vec::new());
}

#[inline]
fn get_sector_number(offset: i32) -> usize {
    (offset >> 8) as usize & 0xFFFFFF
}

#[inline]
fn get_num_sectors(offset: i32) -> usize {
    (offset & 0xFF) as usize
}

#[inline]
fn size_to_sectors(size: usize) -> usize {
    size.div_ceil(SECTOR_BYTES)
}

fn epoch_seconds() -> i32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i32)
        .unwrap_or(0)
}

/// Flush `dir` so a creation/rename/removal inside it is durable. Unix
/// only: Windows cannot open a directory to `fsync` it, and NTFS journals
/// renames itself. Errors propagate on Unix — a flush boundary that
/// silently skipped its directory would publish names without data.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), AnvilError> {
    Ok(File::open(dir)?.sync_all()?)
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<(), AnvilError> {
    Ok(())
}

/// Fill `buf` from `r` until it is full or the file ends, and return the bytes
/// read. `Interrupted` is retried. Any other error propagates: a failed header
/// read must not look like an empty file, or the next save would overwrite the
/// header and orphan every chunk in the region.
fn read_available<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

impl RegionFile {
    /// Write the header timestamp table deterministically (`Some(epoch
    /// seconds)`) instead of with the wall clock — see [`Self::fixed_timestamp`].
    pub fn set_fixed_timestamp(&mut self, epoch_seconds: Option<i32>) {
        self.fixed_timestamp = epoch_seconds;
    }

    /// The stamp a header write applies to its slot
    /// (`timestamps.put(offsetIndex, getTimestamp())`, `RegionFile`).
    fn timestamp_value(&self) -> i32 {
        self.fixed_timestamp.unwrap_or_else(epoch_seconds)
    }

    /// Arm a one-shot deterministic write failure for tests: the
    /// `(skip + 1)`-th write at `point` returns an I/O error carrying
    /// `message` (e.g. a simulated ENOSPC/EIO) and consumes the fault, so
    /// the caller's retry runs clean. Arming replaces any fault already
    /// armed at the same point; faults at other points stay armed.
    #[cfg(test)]
    fn set_write_fault_for_test(&mut self, point: WriteFaultPoint, skip: usize, message: &'static str) {
        self.set_write_fault_times_for_test(point, skip, 1, message);
    }

    /// Like [`Self::set_write_fault_for_test`] but the fault fires
    /// `fires` times before it is consumed, so a test can fail a write
    /// *and* the rollback write that tries to undo it (double failure).
    #[cfg(test)]
    fn set_write_fault_times_for_test(
        &mut self,
        point: WriteFaultPoint,
        skip: usize,
        fires: u32,
        message: &'static str,
    ) {
        self.write_fault.retain(|f| f.point != point);
        self.write_fault.push(WriteFault {
            point,
            skip,
            remaining: fires.max(1),
            message,
        });
    }

    /// Fail the armed test fault when `point` is reached; a no-op in
    /// production and when `skip` writes still have to succeed first.
    #[inline]
    fn fault_gate(&mut self, point: WriteFaultPoint) -> Result<(), AnvilError> {
        #[cfg(test)]
        {
            if let Some(pos) = self.write_fault.iter().position(|f| f.point == point) {
                if self.write_fault[pos].skip > 0 {
                    self.write_fault[pos].skip -= 1;
                } else {
                    let fault = &self.write_fault[pos];
                    let (message, remaining) = (fault.message, fault.remaining);
                    if remaining > 1 {
                        self.write_fault[pos].remaining -= 1;
                    } else {
                        self.write_fault.remove(pos);
                    }
                    return Err(std::io::Error::new(std::io::ErrorKind::Other, message).into());
                }
            }
        }
        #[cfg(not(test))]
        {
            let _ = point;
        }
        Ok(())
    }

    /// Combine the failure that triggered a rollback with the rollback's
    /// own failure, so neither I/O error is silently dropped.
    fn rollback_combined(original: &AnvilError, rollback: &str) -> AnvilError {
        AnvilError::Io(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("{original}; rollback failed: {rollback}"),
        ))
    }

    /// Open (creating if `create` and missing) a region file. Always
    /// read-write like vanilla's `RegionFile` ("rw"): callers cache the
    /// handle a load opened and later save through it.
    /// `external_dir` is where oversized `.mcc` chunks live (the region
    /// directory itself).
    pub fn open(path: &Path, external_dir: &Path, create: bool) -> Result<Self, AnvilError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .open(path)?;
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            // Region files are accessed randomly by 4 KiB sector offsets: suppress
            // kernel sequential page-cache readahead (`FM8`).
            unsafe {
                libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
            }
        }
        let mut rf = Self {
            file,
            path: path.to_path_buf(),
            external_dir: external_dir.to_path_buf(),
            offsets: [0; SECTOR_INTS],
            timestamps: [0; SECTOR_INTS],
            malformed: [false; SECTOR_INTS],
            unchecked: [false; SECTOR_INTS],
            rollback_failed: [false; SECTOR_INTS],
            used: RegionBitmap::default(),
            write_version: DEFAULT_VERSION,
            fixed_timestamp: None,
            write_fault: Vec::new(),
        };
        rf.used.force(0, 2); // header occupies sectors 0-1
        // Creation ordering: a newly created (still 0-byte) file gets its
        // full 8 KiB zero header written and synced — file and containing
        // directory — before any chunk sector or header slot is published
        // through this handle. A crash after this point can leave orphan
        // sectors but never a short, torn header table; a crash before it
        // leaves the 0-byte file `open` already treats as fresh.
        if create && rf.file.metadata()?.len() == 0 {
            rf.file.seek(SeekFrom::Start(0))?;
            rf.file.write_all(&[0u8; HEADER_BYTES])?;
            rf.file.sync_all()?;
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    sync_dir(parent)?;
                }
            }
        }
        let file_size = rf.file.metadata()?.len();
        let mut header = [0u8; HEADER_BYTES];
        rf.file.seek(SeekFrom::Start(0))?;
        let read = read_available(&mut rf.file, &mut header)?;
        if read > 0 && read < HEADER_BYTES {
            // Fail closed: a partially written header table cannot be
            // trusted — installing the zero-filled tail as "no chunks"
            // would let the next save regenerate over every live chunk
            // whose slot sits past the truncation point.
            return Err(AnvilError::MalformedHeader(format!(
                "region file {} has truncated header: {read} of {HEADER_BYTES} bytes",
                path.display(),
            )));
        }
        for i in 0..SECTOR_INTS {
            rf.offsets[i] = i32::from_be_bytes(header[i * 4..i * 4 + 4].try_into().unwrap());
            rf.timestamps[i] =
                i32::from_be_bytes(header[SECTOR_BYTES + i * 4..SECTOR_BYTES + i * 4 + 4].try_into().unwrap());
        }
        // Vanilla validation (RegionFile).
        for i in 0..SECTOR_INTS {
            let offset = rf.offsets[i];
            if offset == 0 {
                continue;
            }
            let sector = get_sector_number(offset);
            let count = get_num_sectors(offset);
            if sector < 2 {
                tracing::warn!("{}: sector {sector} at index {i} overlaps header", path.display());
            } else if count == 0 {
                tracing::warn!("{}: zero-size sector at index {i}", path.display());
            } else if sector * SECTOR_BYTES + CHUNK_HEADER_SIZE > file_size as usize {
                tracing::warn!("{}: sector {sector} out of bounds at index {i}", path.display());
            } else {
                rf.unchecked[i] = true;
                rf.used.force(sector, count);
                continue;
            }
            // Fail closed WITHOUT touching the disk: the invalid word stays
            // exactly as found (the stored bytes are the operator's repair
            // evidence), the slot is remembered in `malformed` so reads and
            // writes of this position refuse instead of treating the chunk
            // as absent, and its claimed sectors stay reserved below so a
            // later allocation can never alias them when the file grows to
            // meet the claim. Vanilla zeroes the slot and rewrites the
            // header on the next write; this port preserves the bytes —
            // regenerating over an unreadable chunk destroys player builds
            // that a repair could have saved.
            rf.malformed[i] = true;
            if sector >= 2 && count > 0 {
                rf.used.force(sector, count);
            }
        }
        Ok(rf)
    }

    /// This file's path (`r.<x>.<z>.mca` under the region directory).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether `pos`'s header slot failed validation at open (see the
    /// `malformed` field): the stored entry is present but unreadable,
    /// and neither reads nor writes may touch it.
    pub fn malformed_slot(&self, pos: ChunkPos) -> bool {
        self.malformed[Self::offset_index(pos)]
    }

    fn refuse_if_malformed(&self, pos: ChunkPos) -> Result<(), AnvilError> {
        if self.malformed_slot(pos) {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} in {} has a malformed header slot; stored entry left untouched",
                self.path.display(),
            )));
        }
        Ok(())
    }

    /// A slot whose failure rollback itself failed (see the
    /// `rollback_failed` field) is quarantined on this handle: reads must
    /// not serve the possibly-uncommitted chunk, writes must not reuse
    /// sectors the on-disk header may already reference or stage over
    /// (and thereby delete) the last external backup. Classified as
    /// transient I/O — the remedy is committed-redo replay
    /// (`prepare_replay_slot`, which clears the slot) or reopening the
    /// handle for that replay, not a plain retry.
    fn refuse_if_rollback_failed(&self, pos: ChunkPos) -> Result<(), AnvilError> {
        if self.rollback_failed[Self::offset_index(pos)] {
            return Err(AnvilError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!(
                    "chunk {pos:?} in {} has a failed rollback; slot quarantined until redo replay or reopen",
                    self.path.display(),
                ),
            )));
        }
        Ok(())
    }

    fn admit_write(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        self.refuse_if_rollback_failed(pos)?;
        let i = Self::offset_index(pos);
        if self.unchecked[i] {
            // A previously out-of-bounds offset can appear in bounds after
            // another write grows the file. The reserved hole has no frame
            // until the file really covers it: the frame must fit inside
            // the allocated sectors AND inside the real EOF. A short file
            // is malformed (fail closed, slot preserved), never admitted
            // for a blind overwrite. A genuine I/O error keeps the slot
            // unchecked so a retry re-examines it.
            let offset = self.offsets[i];
            let sector = get_sector_number(offset);
            let count = get_num_sectors(offset);
            let sector_start = (sector * SECTOR_BYTES) as u64;
            let file_size = self.file.metadata()?.len();
            let mut buf = [0; 4];
            let got = if sector < 2 || count == 0 || sector_start + 4 > file_size {
                0
            } else {
                self.file.seek(SeekFrom::Start(sector_start))?;
                read_available(&mut self.file, &mut buf)?
            };
            if got < 4 {
                self.malformed[i] = true;
            } else {
                let len = i32::from_be_bytes(buf);
                self.malformed[i] = len <= 0
                    || len as usize > count * SECTOR_BYTES - 4
                    || sector_start + 4 + len as u64 > file_size;
            }
            self.unchecked[i] = false;
        }
        self.refuse_if_malformed(pos)
    }

    /// Remove `pos`'s `.mcc` stream durably: unlink then flush the
    /// containing directory so the deletion itself survives a crash. An
    /// absent stream is already deleted. Other failures propagate.
    fn remove_external_durable(&self, pos: ChunkPos) -> Result<(), AnvilError> {
        match std::fs::remove_file(Self::external_chunk_path(&self.external_dir, pos)) {
            Ok(()) => sync_dir(&self.external_dir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Zero only slot `idx` on disk and in memory, freeing its claimed
    /// sectors. Used exclusively by committed-redo replay preparation;
    /// normal quarantine paths never call this.
    fn clear_slot_for_replay(&mut self, pos: ChunkPos, idx: usize) -> Result<(), AnvilError> {
        let offset = self.offsets[idx];
        let old_timestamp = self.timestamps[idx];
        let new_timestamp = self.timestamp_value();
        // Commit nothing in memory until both header words land; on
        // failure restore the old words on disk (the offset word may
        // already have replaced them) and leave every table untouched.
        if let Err(e) = self.patch_header_words_values(idx, 0, new_timestamp) {
            // Even redo preparation can double-fail: if restoring the old
            // words also fails, the slot stays quarantined
            // (`rollback_failed`) so no later normal write reuses sectors
            // or external names the disk may still reference; the next
            // redo preparation retries the clear.
            return Err(match self.restore_header_words(idx, offset, old_timestamp) {
                Ok(()) => e,
                Err(re) => {
                    self.rollback_failed[idx] = true;
                    Self::rollback_combined(&e, &format!("header word restore: {re}"))
                }
            });
        }
        self.offsets[idx] = 0;
        self.timestamps[idx] = new_timestamp;
        let sector = get_sector_number(offset);
        let count = get_num_sectors(offset);
        if sector >= 2 && count > 0 {
            self.used.free(sector, count);
        }
        self.malformed[idx] = false;
        self.rollback_failed[idx] = false;
        self.unchecked[idx] = false;
        // The slot no longer references any external stream; drop a stale
        // `.mcc` for this position only (siblings keep theirs).
        self.remove_external_durable(pos)
    }

    /// Prepare one slot for overwriting by a checksummed, committed redo
    /// record (see `RegionCache::prepare_replay`). A torn slot — malformed
    /// header word, or a ZERO/EOF/truncated data sector or invalid framing
    /// length — is cleared (only that slot's word; every other header word
    /// and healthy chunk is left byte-identical). A healthy slot is left
    /// untouched for the normal write to replace. An absent slot (clean
    /// miss, including an entity tombstone target) is a no-op.
    fn prepare_replay_slot(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        let idx = Self::offset_index(pos);
        let offset = self.offsets[idx];
        if offset == 0 {
            self.malformed[idx] = false;
            self.rollback_failed[idx] = false;
            self.unchecked[idx] = false;
            return Ok(());
        }
        if self.malformed[idx] {
            return self.clear_slot_for_replay(pos, idx);
        }
        // A failed-rollback slot may carry a fully framed *uncommitted*
        // sector (or a published-but-uncommitted `.mcc`): framing health
        // proves nothing, so the redo target is cleared like a torn slot
        // and the following replay write replaces it wholesale.
        if self.rollback_failed[idx] {
            return self.clear_slot_for_replay(pos, idx);
        }
        let sector = get_sector_number(offset);
        let count = get_num_sectors(offset);
        if sector < 2 || count == 0 {
            return self.clear_slot_for_replay(pos, idx);
        }
        let sector_start = (sector * SECTOR_BYTES) as u64;
        let mut buf = [0u8; 4];
        self.file.seek(SeekFrom::Start(sector_start))?;
        let got = read_available(&mut self.file, &mut buf)?;
        if got < 4 {
            // EOF inside the framing length: the header word was published
            // but the data sector never landed (or the file was truncated).
            return self.clear_slot_for_replay(pos, idx);
        }
        let len = i32::from_be_bytes(buf);
        let file_size = self.file.metadata()?.len();
        if len <= 0
            || len as usize > count * SECTOR_BYTES - CHUNK_HEADER_SIZE + 1
            || (file_size as usize) < sector_start as usize + 4 + len as usize
        {
            // ZERO/invalid length, a length past the allocated sectors, or
            // a frame the file ends inside of: torn, never healthy data.
            return self.clear_slot_for_replay(pos, idx);
        }
        // Framing is present and in bounds: healthy (the normal write path
        // replaces it, allocating fresh sectors). Mark it checked so the
        // following write does not re-read it.
        self.unchecked[idx] = false;
        Ok(())
    }

    fn external_chunk_path(external_dir: &Path, pos: ChunkPos) -> PathBuf {
        external_dir.join(format!("c.{}.{}.mcc", pos.x, pos.z))
    }

    #[inline]
    fn offset_index(pos: ChunkPos) -> usize {
        (pos.x & 31) as usize + (pos.z & 31) as usize * 32
    }

    /// `hasChunk` — offset slot occupied (no payload validation). A
    /// failed-rollback slot reports absent on this handle even though the
    /// in-memory word is the old one: its on-disk state is unknown.
    pub fn has_chunk(&self, pos: ChunkPos) -> bool {
        let idx = Self::offset_index(pos);
        self.offsets[idx] != 0 && !self.malformed[idx] && !self.rollback_failed[idx]
    }
}


/// Per-worker scratch for [`RegionFile::read_chunk`]: the raw sector buffer,
/// the decompressed payload buffer and the zlib inflater are all reused
/// across chunks, so an ordinary load allocates nothing (the way vanilla's
/// `IOWorker` reuses its `RegionFile` handle; `RegionFileVersion.VERSION_DEFLATE`
/// is the default stream). One per `ChunkIo` worker / `ChunkStore`.
pub struct ReadScratch {
    /// Raw sector bytes read off disk (includes the 5-byte chunk header).
    sectors: Vec<u8>,
    /// Decompressed NBT payload of the last chunk read.
    payload: Vec<u8>,
    /// zlib inflater reused across chunks (`inflater.reset(true)`).
    zlib: flate2::Decompress,
}

impl ReadScratch {
    pub fn new() -> Self {
        ReadScratch {
            sectors: Vec::new(),
            payload: Vec::new(),
            zlib: flate2::Decompress::new(true),
        }
    }
}

impl Default for ReadScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl RegionFile {
    /// Read a chunk's decompressed NBT payload into `scratch.payload`
    /// (or a borrow of `scratch.sectors` for the uncompressed form).
    /// `Ok(None)` = not present (mirrors `getChunkDataInputStream` → null).
    /// The returned bytes are overwritten by the next `read_chunk` on the
    /// same scratch — decode them before the next read.
    pub fn read_chunk<'a>(
        &mut self,
        pos: ChunkPos,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        self.refuse_if_malformed(pos)?;
        self.refuse_if_rollback_failed(pos)?;
        let i = Self::offset_index(pos);
        let result = Self::read_at_offset(&mut self.file, &self.external_dir, pos, self.offsets[i], scratch);
        if matches!(result, Err(AnvilError::MalformedHeader(_))) {
            self.malformed[i] = true;
        }
        self.unchecked[i] = result.is_err() && !self.malformed[i];
        result
    }

    /// Unlike `read_chunk`, this handle is not the writer. Fetch the
    /// slot immediately before reading its payload, not at region open.
    fn read_chunk_fresh<'a>(
        file: &mut File,
        external_dir: &Path,
        pos: ChunkPos,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        let mut offset = [0; 4];
        file.seek(SeekFrom::Start((Self::offset_index(pos) * 4) as u64))?;
        match file.read_exact(&mut offset) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let offset = i32::from_be_bytes(offset);
        if offset != 0 && (get_sector_number(offset) < 2 || get_num_sectors(offset) == 0) {
            // A present-but-invalid slot is corruption, not a miss: the
            // caller must not treat the chunk as absent.
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} has malformed header word {offset:#x}"
            )));
        }
        Self::read_at_offset(file, external_dir, pos, offset, scratch)
    }

    fn read_at_offset<'a>(
        file: &mut File,
        external_dir: &Path,
        pos: ChunkPos,
        offset: i32,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        if offset == 0 {
            return Ok(None);
        }
        let sector = get_sector_number(offset);
        let count = get_num_sectors(offset);
        // Vanilla allocates the full slice and `read`s it, treating a short
        // read as truncation (`remaining() < 5` / `< streamLength` → null).
        // `read_exact` would turn those into hard errors instead.
        scratch.sectors.clear();
        scratch.sectors.resize(count * SECTOR_BYTES, 0);
        file.seek(SeekFrom::Start((sector * SECTOR_BYTES) as u64))?;
        let mut got = 0usize;
        while got < scratch.sectors.len() {
            match file.read(&mut scratch.sectors[got..])? {
                0 => break,
                n => got += n,
            }
        }
        scratch.sectors.truncate(got);
        if scratch.sectors.len() < CHUNK_HEADER_SIZE {
            // The slot claims a chunk but the file ends inside its 5-byte
            // framing header: present-but-corrupt, never a clean miss
            // (a miss would let generation overwrite the stored bytes).
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} truncated chunk header: {} of {CHUNK_HEADER_SIZE} bytes",
                scratch.sectors.len()
            )));
        }
        let length = i32::from_be_bytes(scratch.sectors[0..4].try_into().unwrap());
        let version = scratch.sectors[4];
        if length <= 0 {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} has invalid length {length} in chunk header"
            )));
        }
        let stream_len = length as usize - 1;
        if version & EXTERNAL_STREAM_FLAG != 0 {
            // External `.mcc` — stream is the whole file; reuse the sector
            // buffer to hold it.
            let real_version = version & !EXTERNAL_STREAM_FLAG;
            let path = Self::external_chunk_path(external_dir, pos);
            scratch.sectors.clear();
            match File::open(&path) {
                Ok(mut f) => {
                    f.read_to_end(&mut scratch.sectors)?;
                }
                // A stub whose stream file is gone is a damaged entry, not
                // an absent chunk and not a transient error.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(AnvilError::MalformedHeader(format!(
                        "chunk {pos:?} external stream {} is missing",
                        path.display()
                    )));
                }
                Err(e) => return Err(e.into()),
            }
            let ReadScratch { sectors, payload, zlib } = scratch;
            return decompress_into(sectors, real_version, payload, zlib).map(Some);
        }
        if stream_len > scratch.sectors.len() - CHUNK_HEADER_SIZE {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} truncated: expected {stream_len} stream bytes, {} available",
                scratch.sectors.len() - CHUNK_HEADER_SIZE
            )));
        }
        let ReadScratch { sectors, payload, zlib } = scratch;
        decompress_into(
            &sectors[CHUNK_HEADER_SIZE..CHUNK_HEADER_SIZE + stream_len],
            version,
            payload,
            zlib,
        )
        .map(Some)
    }

    /// Read the raw framed compression version + compressed stream bytes without
    /// decompressing, so callers can decompress and decode batches in parallel.
    pub fn read_raw_chunk_stream(
        &mut self,
        pos: ChunkPos,
        scratch: &mut ReadScratch,
    ) -> Result<Option<(u8, Vec<u8>)>, AnvilError> {
        self.refuse_if_malformed(pos)?;
        self.refuse_if_rollback_failed(pos)?;
        let i = Self::offset_index(pos);
        let result =
            Self::read_raw_at_offset(&mut self.file, &self.external_dir, pos, self.offsets[i], scratch);
        if matches!(result, Err(AnvilError::MalformedHeader(_))) {
            self.malformed[i] = true;
        }
        self.unchecked[i] = result.is_err() && !self.malformed[i];
        result
    }

    fn read_raw_at_offset(
        file: &mut File,
        external_dir: &Path,
        pos: ChunkPos,
        offset: i32,
        scratch: &mut ReadScratch,
    ) -> Result<Option<(u8, Vec<u8>)>, AnvilError> {
        if offset == 0 {
            return Ok(None);
        }
        let sector = get_sector_number(offset);
        let count = get_num_sectors(offset);
        scratch.sectors.clear();
        scratch.sectors.resize(count * SECTOR_BYTES, 0);
        file.seek(SeekFrom::Start((sector * SECTOR_BYTES) as u64))?;
        let mut got = 0usize;
        while got < scratch.sectors.len() {
            match file.read(&mut scratch.sectors[got..])? {
                0 => break,
                n => got += n,
            }
        }
        scratch.sectors.truncate(got);
        if scratch.sectors.len() < CHUNK_HEADER_SIZE {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} truncated chunk header: {} of {CHUNK_HEADER_SIZE} bytes",
                scratch.sectors.len()
            )));
        }
        let length = i32::from_be_bytes(scratch.sectors[0..4].try_into().unwrap());
        let version = scratch.sectors[4];
        if length <= 0 {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} has invalid length {length} in chunk header"
            )));
        }
        let stream_len = length as usize - 1;
        if version & EXTERNAL_STREAM_FLAG != 0 {
            let real_version = version & !EXTERNAL_STREAM_FLAG;
            let path = Self::external_chunk_path(external_dir, pos);
            let mut raw = Vec::new();
            match File::open(&path) {
                Ok(mut f) => {
                    f.read_to_end(&mut raw)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(AnvilError::MalformedHeader(format!(
                        "chunk {pos:?} external stream {} is missing",
                        path.display()
                    )));
                }
                Err(e) => return Err(e.into()),
            }
            return Ok(Some((real_version, raw)));
        }
        if stream_len > scratch.sectors.len() - CHUNK_HEADER_SIZE {
            return Err(AnvilError::MalformedHeader(format!(
                "chunk {pos:?} truncated: expected {stream_len} stream bytes, {} available",
                scratch.sectors.len() - CHUNK_HEADER_SIZE
            )));
        }
        Ok(Some((
            version,
            scratch.sectors[CHUNK_HEADER_SIZE..CHUNK_HEADER_SIZE + stream_len].to_vec(),
        )))
    }

    /// Write a chunk payload (already-compressed bytes NOT expected — pass
    /// the raw serialized NBT; compression happens here, zlib by default
    /// like `RegionFileVersion.DEFAULT`).
    pub fn write_chunk(&mut self, pos: ChunkPos, nbt_payload: &[u8]) -> Result<(), AnvilError> {
        self.admit_write(pos)?;
        REGION_WRITE_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            compress_zlib_framed_into(nbt_payload, self.write_version, region_zlib_level(), &mut buf);
            self.write_bytes(pos, &buf)
        })
    }

    /// Write an already zlib-compressed chunk NBT payload (canonical region level)
    /// into the region file with identical framing and header updates as [`Self::write_chunk`].
    pub fn write_compressed_chunk(
        &mut self,
        pos: ChunkPos,
        compressed: &[u8],
    ) -> Result<(), AnvilError> {
        self.admit_write(pos)?;
        REGION_WRITE_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.clear();
            buf.reserve(CHUNK_HEADER_SIZE + compressed.len());
            // length covers version byte + payload (ChunkBuffer.close).
            let stream_len = (compressed.len() + 1) as i32;
            buf.extend_from_slice(&stream_len.to_be_bytes());
            buf.push(self.write_version);
            buf.extend_from_slice(compressed);
            self.write_bytes(pos, &buf)
        })
    }

    /// Batch-write already zlib-compressed chunk payloads belonging to this
    /// region file: allocates all sectors, coalesces contiguous sector runs
    /// into single `write_all` syscalls, and flushes the full 8 KiB header in
    /// one positioned write instead of `2 * N` per-chunk header patches.
    ///
    /// Duplicate `ChunkPos` entries: only the last occurrence is planned
    /// (see the `[u64; 16]` dedup below), so a repeated position — internal
    /// or external — allocates one sector run, stages one `.mcc` temp, and
    /// reads back the last payload.
    ///
    /// Failure contract: planning mutates no header table and frees no old
    /// sector. Every data run lands, then external streams are published,
    /// then the header — and only after all three succeed are the
    /// in-memory tables committed and old sectors freed. Any failure
    /// (data, external staging/publication, or the header write itself)
    /// rolls every planned entry back: allocations freed, staged/external
    /// streams restored or dropped, the on-disk header re-written with the
    /// old tables, and every pre-batch payload still readable — so a
    /// later successful batch can never flush a speculative offset. If a
    /// rollback write itself fails (header restore, or restoring a
    /// published `.mcc`), the affected slots are marked
    /// `rollback_failed`: their planned sectors stay allocated, reads and
    /// normal writes refuse until committed-redo replay
    /// (`prepare_replay_slot`) clears them, and the combined error is
    /// returned instead of silently dropping the rollback failure.
    pub fn write_compressed_batch(
        &mut self,
        chunks: &[(ChunkPos, &[u8])],
    ) -> Result<(), AnvilError> {
        if chunks.is_empty() {
            return Ok(());
        }
        // Fail the whole batch before any sector is planned or written: a
        // malformed slot anywhere in the batch must not be overwritten,
        // and a partially applied batch would leave the region half-saved.
        for &(pos, _) in chunks {
            self.admit_write(pos)?;
        }
        if chunks.len() == 1 {
            return self.write_compressed_chunk(chunks[0].0, chunks[0].1);
        }
        // Dedup repeated positions cheaply: a reverse walk over the
        // 1024-slot index space (`[u64; 16]` seen-bitmap) keeps only the
        // *last* occurrence of each slot; reversing the kept entry order
        // restores input order among distinct slots. Superseded entries
        // allocate no sectors and stage no `.mcc` temp, so duplicates can
        // neither leak the earlier run nor collide on the per-position
        // temp/backup names.
        let mut seen: [u64; 16] = [0; 16];
        let mut order: Vec<usize> = Vec::with_capacity(chunks.len());
        for entry in (0..chunks.len()).rev() {
            let idx = Self::offset_index(chunks[entry].0);
            let slot_mask = 1u64 << (idx % 64);
            if seen[idx / 64] & slot_mask != 0 {
                continue; // superseded by a later entry for this position
            }
            seen[idx / 64] |= slot_mask;
            order.push(entry);
        }
        order.reverse();
        let mut planned: Vec<BatchPlanned<'_>> = Vec::with_capacity(chunks.len());
        for &entry in &order {
            let (pos, compressed) = chunks[entry];
            let idx = Self::offset_index(pos);
            let total_len = CHUNK_HEADER_SIZE + compressed.len();
            let raw_sectors = size_to_sectors(total_len);
            let external = raw_sectors >= EXTERNAL_CHUNK_THRESHOLD;
            let sectors_needed = if external { 1 } else { raw_sectors };
            let new_sector = self.used.allocate(sectors_needed);
            let stage = if external {
                match self.stage_external(pos, compressed) {
                    Ok(stage) => Some(stage),
                    Err(e) => {
                        self.used.free(new_sector, sectors_needed);
                        // Nothing is published yet, so rollback cannot
                        // fail in a way that strands a referenced stream.
                        let _ = self.rollback_batch(&planned, false);
                        return Err(e);
                    }
                }
            } else {
                None
            };
            planned.push(BatchPlanned {
                idx,
                new_sector,
                sectors_needed,
                old_offset: self.offsets[idx],
                new_timestamp: self.timestamp_value(),
                compressed,
                external: stage,
            });
        }
        if planned.is_empty() {
            return Ok(());
        }
        // Coalesce contiguous runs of newly allocated sectors into single positioned
        // writes (`pwrite`) using a reusable TLS scratch buffer.
        planned.sort_unstable_by_key(|p| p.new_sector);
        // Write-ordering invariant: every data run lands first and the
        // 8 KiB header table is published only afterwards (below). A crash
        // mid-batch therefore leaves orphan sectors behind a stale/zero
        // header — readable as absent or still-old chunks — never a header
        // that publishes sectors whose data never arrived. (The former
        // fresh-file optimisation prepended the header to the first run in
        // a single `pwrite`: `pwrite` gives no cross-page crash ordering,
        // so a crash could persist the header page without the data page
        // — exactly that torn state. Note `pwrite` alone is not a
        // durability barrier either way; crash-durability of any of these
        // writes still comes from `sync()`/`close()` fsyncs, not from the
        // write having landed in the page cache.)
        let runs_result = REGION_BATCH_SCRATCH.with(|cell| -> Result<(), AnvilError> {
            let mut run_buf = cell.borrow_mut();
            let mut i = 0usize;
            while i < planned.len() {
                let run_start = planned[i].new_sector;
                let mut run_end = run_start + planned[i].sectors_needed;
                let mut j = i + 1;
                while j < planned.len() && planned[j].new_sector == run_end {
                    run_end += planned[j].sectors_needed;
                    j += 1;
                }
                let total_bytes = (run_end - run_start) * SECTOR_BYTES;
                run_buf.clear();
                run_buf.reserve(total_bytes);
                for p in &planned[i..j] {
                    let padded = p.sectors_needed * SECTOR_BYTES;
                    let written = if p.external.is_some() {
                        // The 1-sector stub (version | external flag); the
                        // stream itself was staged to its `.mcc` file.
                        run_buf.extend_from_slice(&[0, 0, 0, 1, self.write_version | EXTERNAL_STREAM_FLAG]);
                        CHUNK_HEADER_SIZE
                    } else {
                        let stream_len = (p.compressed.len() + 1) as i32;
                        run_buf.extend_from_slice(&stream_len.to_be_bytes());
                        run_buf.push(self.write_version);
                        run_buf.extend_from_slice(p.compressed);
                        CHUNK_HEADER_SIZE + p.compressed.len()
                    };
                    if written < padded {
                        let new_len = run_buf.len() + (padded - written);
                        run_buf.resize(new_len, 0);
                    }
                }
                self.write_at((run_start * SECTOR_BYTES) as u64, &run_buf, WriteFaultPoint::Data)?;
                i = j;
            }
            // Cap retained TLS capacity so giant offline batches do not pin multi-MiB forever.
            if run_buf.capacity() > 4 * 1024 * 1024 {
                run_buf.clear();
                run_buf.shrink_to(256 * 1024);
            }
            Ok(())
        });
        if let Err(e) = runs_result {
            // Nothing is published yet, so rollback cannot fail in a way
            // that strands a referenced stream.
            let _ = self.rollback_batch(&planned, false);
            return Err(e);
        }
        // Publish external streams only once every stub/data sector they
        // reference is on disk; a failure here still leaves the header
        // untouched, and rollback restores any already-published stream
        // from its backup.
        let mut publish_err = None;
        for p in &mut planned {
            if let Some(stage) = &mut p.external {
                if let Err(e) = self.publish_external(stage) {
                    publish_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = publish_err {
            return Err(match self.rollback_batch(&planned, false) {
                None => e,
                Some(rb) => Self::rollback_combined(&e, &rb),
            });
        }
        let header = self.build_header(&planned);
        if let Err(e) = self.write_at(0, &header, WriteFaultPoint::Header) {
            // The header write may have landed partially: rewrite the old
            // table over it, then roll externals back. If the restore
            // itself fails, the on-disk header may now reference planned
            // sectors, so every planned slot is quarantined
            // (`rollback_failed`) and every planned sector stays
            // allocated — a later allocation must never alias a sector
            // the disk header might point at, and committed-redo replay
            // is the way back in. The rollback failure is reported
            // combined with the original, never dropped.
            let old_header = self.build_header(&[]);
            let restore_err = self.write_at(0, &old_header, WriteFaultPoint::Header).err();
            if restore_err.is_some() {
                for p in &planned {
                    self.rollback_failed[p.idx] = true;
                }
            }
            let rb_err = self.rollback_batch(&planned, restore_err.is_some());
            return Err(match (restore_err, rb_err) {
                (Some(re), Some(rb)) => Self::rollback_combined(
                    &e,
                    &format!("header restore: {re}; {rb}"),
                ),
                (Some(re), None) => {
                    Self::rollback_combined(&e, &format!("header restore: {re}"))
                }
                (None, Some(rb)) => Self::rollback_combined(&e, &rb),
                (None, None) => e,
            });
        }
        // Commit point in this process: the header write landed over
        // payloads that had already landed. This is visibility, not
        // crash-durability — `pwrite` does not fsync; durability of the
        // .mca bytes still requires `sync()`/`close()` (external streams
        // are synced at staging/publication).
        for p in &planned {
            self.offsets[p.idx] = ((p.new_sector << 8) | p.sectors_needed) as i32;
            self.timestamps[p.idx] = p.new_timestamp;
        }
        for p in &planned {
            if let Some(stage) = &p.external {
                self.commit_external_stage(stage);
            }
            let old_sector = get_sector_number(p.old_offset);
            let old_count = get_num_sectors(p.old_offset);
            if old_sector != 0 {
                self.used.free(old_sector, old_count);
            }
        }
        Ok(())
    }

    /// `RegionFile.write` (RegionFile).
    ///
    /// Failure contract: the new sectors are allocated, the payload (or
    /// stub + staged `.mcc`) is written, and only then are the two header
    /// words patched; the in-memory tables commit and the old sectors are
    /// freed only after the patch succeeds. Any failure frees the new
    /// allocation, restores the old header words on disk if the patch may
    /// have landed partially, and rolls a published external stream back
    /// to its backup — the old payload stays readable through this handle
    /// and after reopen, and no speculative offset is ever in the tables
    /// for a later full-header batch flush to publish. If a rollback
    /// itself fails (header-word restore or published-stream restore),
    /// the slot is instead marked `rollback_failed`: the new sector stays
    /// allocated, the external backup is preserved, reads/writes refuse
    /// until committed-redo replay clears the slot, and the combined
    /// error is returned.
    fn write_bytes(&mut self, pos: ChunkPos, data: &[u8]) -> Result<(), AnvilError> {
        let idx = Self::offset_index(pos);
        let old_offset = self.offsets[idx];
        let old_timestamp = self.timestamps[idx];
        let old_sector = get_sector_number(old_offset);
        let old_count = get_num_sectors(old_offset);

        let raw_sectors = size_to_sectors(data.len());
        let external = raw_sectors >= EXTERNAL_CHUNK_THRESHOLD;
        let sectors_needed = if external { 1 } else { raw_sectors };

        let mut stage = if external {
            // Oversized → external .mcc + 1-sector stub (RegionFile).
            // Stage before allocating: a staging failure has taken no
            // sector and touched no target.
            Some(self.stage_external(pos, &data[CHUNK_HEADER_SIZE..])?)
        } else {
            None
        };
        let new_sector = self.used.allocate(sectors_needed);
        let data_result = if external {
            let stub = [0u8, 0, 0, 1, self.write_version | EXTERNAL_STREAM_FLAG];
            self.write_at((new_sector * SECTOR_BYTES) as u64, &stub, WriteFaultPoint::Data)
        } else {
            self.write_at((new_sector * SECTOR_BYTES) as u64, data, WriteFaultPoint::Data)
        };
        if let Err(e) = data_result {
            if let Some(stage) = &stage {
                // Unpublished stage: rollback drops inert temp/backup
                // names only, target untouched, so it cannot strand a
                // referenced stream (see `rollback_external_stage`).
                let _ = self.rollback_external_stage(stage);
            }
            self.used.free(new_sector, sectors_needed);
            return Err(e);
        }
        if let Some(stage) = &mut stage {
            if let Err(e) = self.publish_external(stage) {
                // The stream may already be renamed over the target
                // (directory-sync failure after rename): restoring the
                // backup is part of the rollback contract, and if *that*
                // fails the slot is quarantined with its backup intact.
                match self.rollback_external_stage(stage) {
                    Ok(()) => {
                        self.used.free(new_sector, sectors_needed);
                        return Err(e);
                    }
                    Err(re) => {
                        self.rollback_failed[idx] = true;
                        return Err(Self::rollback_combined(
                            &e,
                            &format!("published external rollback: {re}"),
                        ));
                    }
                }
            }
        }
        let new_offset = ((new_sector << 8) | sectors_needed) as i32;
        let new_timestamp = self.timestamp_value();
        if let Err(e) = self.patch_header_words_values(idx, new_offset, new_timestamp) {
            let mut rollback_failures: Vec<String> = Vec::new();
            if let Err(re) = self.restore_header_words(idx, old_offset, old_timestamp) {
                rollback_failures.push(format!("header word restore: {re}"));
            }
            if let Some(stage) = &stage {
                if let Err(re) = self.rollback_external_stage(stage) {
                    rollback_failures.push(format!("published external rollback: {re}"));
                }
            }
            if rollback_failures.is_empty() {
                self.used.free(new_sector, sectors_needed);
                return Err(e);
            }
            // Double failure: the disk slot may reference the new sector
            // (or the published stream), so keep the allocation and
            // quarantine the slot for redo replay instead of freeing a
            // sector the header might point at.
            self.rollback_failed[idx] = true;
            return Err(Self::rollback_combined(&e, &rollback_failures.join("; ")));
        }
        // Commit point: payload, external and header all landed (in the
        // page cache — `pwrite` is visibility, not fsync durability;
        // see `RegionFile::sync`).
        self.offsets[idx] = new_offset;
        self.timestamps[idx] = new_timestamp;
        if let Some(stage) = &stage {
            self.commit_external_stage(stage);
        }
        if old_sector != 0 {
            self.used.free(old_sector, old_count);
        }
        Ok(())
    }

    /// `writeToExternalFile` — payload only (the 5-byte header is stripped);
    /// written via temp file + rename (RegionFile).
    ///
    /// Staging: write the temp stream and `sync_all` it, then hard-link
    /// the current target aside as the rollback backup (same directory,
    /// no copy; `NotFound` simply means no backup). The target itself is
    /// untouched until [`Self::publish_external`] renames the temp over
    /// it and flushes the directory, so the caller can land the stub
    /// sector first and only publish once every referenced byte (the
    /// synced stream; the stub sector itself is `pwrite` visibility, not
    /// fsync durability) is in place. Any staging failure removes the
    /// temp and backup. A `rollback_failed` slot refuses *before* the
    /// backup name is touched, so a normal retry can never delete the
    /// last backup of the pre-failure stream.
    fn stage_external(&mut self, pos: ChunkPos, stream: &[u8]) -> Result<ExternalStage, AnvilError> {
        self.refuse_if_rollback_failed(pos)?;
        let target = Self::external_chunk_path(&self.external_dir, pos);
        let tmp = self.external_dir.join(format!("tmp-{}.{}.mcc", pos.x, pos.z));
        let backup = self.external_dir.join(format!("tmp-backup-{}.{}.mcc", pos.x, pos.z));
        let staged = (|| -> Result<ExternalStage, AnvilError> {
            self.fault_gate(WriteFaultPoint::External)?;
            {
                let mut f = File::create(&tmp)?;
                f.write_all(stream)?;
                f.sync_all()?;
            }
            // A stale backup name from an earlier *completed* rollback
            // may linger here; removing it is safe only because the
            // rollback_failed guard above proves no failed rollback is
            // relying on it. Report removal failures rather than letting
            // the hard-link below fail with a misleading EEXIST.
            match std::fs::remove_file(&backup) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let backup = match std::fs::hard_link(&target, &backup) {
                Ok(()) => Some(backup.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            Ok(ExternalStage {
                target: target.clone(),
                tmp: tmp.clone(),
                backup,
                published: false,
            })
        })();
        if staged.is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(&backup);
        }
        staged
    }

    /// Rename a staged stream over its target and flush the containing
    /// directory so the rename survives a crash. `published` is set as
    /// soon as the rename lands, so a directory-flush failure still
    /// rolls back from the backup.
    fn publish_external(&mut self, stage: &mut ExternalStage) -> Result<(), AnvilError> {
        self.fault_gate(WriteFaultPoint::ExternalPublish)?;
        std::fs::rename(&stage.tmp, &stage.target)?;
        stage.published = true;
        sync_dir(&self.external_dir)
    }

    /// Undo of a stage. Unpublished stages lose their temp (and backup
    /// name; the target was never touched): failures there can only
    /// orphan inert `tmp-*` names that the next stage recreates, so they
    /// are best-effort and report `Ok`. Published stages must restore
    /// the backup over the target (or remove the target when there was
    /// no previous stream) and flush the directory; any failure there is
    /// returned to the caller, which quarantines the slot
    /// (`rollback_failed`, backup left in place) instead of pretending
    /// the old stream is back.
    fn rollback_external_stage(&mut self, stage: &ExternalStage) -> Result<(), AnvilError> {
        if stage.published {
            self.fault_gate(WriteFaultPoint::ExternalRollback)?;
            match &stage.backup {
                Some(backup) => std::fs::rename(backup, &stage.target)?,
                None => match std::fs::remove_file(&stage.target) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                },
            }
            sync_dir(&self.external_dir)?;
        } else {
            let _ = std::fs::remove_file(&stage.tmp);
            if let Some(backup) = &stage.backup {
                let _ = std::fs::remove_file(backup);
            }
            let _ = sync_dir(&self.external_dir);
        }
        Ok(())
    }

    /// Drop the rollback backup after the publishing header write has
    /// committed. Best-effort: a leftover `tmp-backup-*` name is inert.
    fn commit_external_stage(&self, stage: &ExternalStage) {
        if let Some(backup) = &stage.backup {
            let _ = std::fs::remove_file(backup);
        }
    }

    /// Roll every staged external back and free planned allocations. The
    /// in-memory header tables were never touched during planning, so
    /// nothing else needs restoring in memory. With `keep_sectors`, no
    /// allocation is freed (the caller already knows the on-disk header
    /// may reference planned sectors after a failed header restore).
    /// A published-stream rollback failure marks that slot
    /// `rollback_failed`, keeps its sector allocated, preserves its
    /// backup, and is returned (combined) to the caller; `None` means
    /// every rollback landed. Unpublished stages report `Ok` by
    /// construction (see `rollback_external_stage`).
    fn rollback_batch(
        &mut self,
        planned: &[BatchPlanned<'_>],
        keep_sectors: bool,
    ) -> Option<String> {
        let mut failures: Vec<String> = Vec::new();
        for p in planned {
            let mut keep = keep_sectors;
            if let Some(stage) = &p.external {
                if stage.published {
                    if let Err(e) = self.rollback_external_stage(stage) {
                        self.rollback_failed[p.idx] = true;
                        keep = true;
                        failures.push(format!("published external rollback for slot {}: {e}", p.idx));
                    }
                } else {
                    let _ = self.rollback_external_stage(stage);
                }
            }
            if !keep {
                self.used.free(p.new_sector, p.sectors_needed);
            }
        }
        if failures.is_empty() {
            None
        } else {
            Some(failures.join("; "))
        }
    }

    /// Serialize the header table: the in-memory tables with `planned`
    /// applied in order (empty `planned` = the current tables, used to
    /// restore the header after a failed batch flush).
    fn build_header(&self, planned: &[BatchPlanned<'_>]) -> [u8; HEADER_BYTES] {
        let mut header = [0u8; HEADER_BYTES];
        for idx in 0..SECTOR_INTS {
            header[idx * 4..idx * 4 + 4].copy_from_slice(&self.offsets[idx].to_be_bytes());
            header[SECTOR_BYTES + idx * 4..SECTOR_BYTES + idx * 4 + 4]
                .copy_from_slice(&self.timestamps[idx].to_be_bytes());
        }
        for p in planned {
            let offset = ((p.new_sector << 8) | p.sectors_needed) as i32;
            header[p.idx * 4..p.idx * 4 + 4].copy_from_slice(&offset.to_be_bytes());
            header[SECTOR_BYTES + p.idx * 4..SECTOR_BYTES + p.idx * 4 + 4]
                .copy_from_slice(&p.new_timestamp.to_be_bytes());
        }
        header
    }

    /// `writeAll` of just this chunk's two header words: the 4-byte offset
    /// slot at `idx * 4` and the 4-byte timestamp at `4096 + idx * 4`
    /// (`RegionFile.write` ends in `header.set(pos, offset)` +
    /// `setTimestamp`, `RegionFile` — two 4-byte writes, not
    /// an 8 KiB rewrite). The rest of the header is already on disk: `open`
    /// either read it into the tables or the file is fresh, where the
    /// untouched bytes read back as zeros just like a full write of the
    /// zeroed table would leave them. Positioned writes, so the data
    /// cursor is untouched; the bytes on disk stay identical to the old
    /// full-header rewrite.
    fn patch_header_words_values(
        &mut self,
        idx: usize,
        offset: i32,
        timestamp: i32,
    ) -> Result<(), AnvilError> {
        self.write_at(idx as u64 * 4, &offset.to_be_bytes(), WriteFaultPoint::Header)?;
        self.write_at(
            (SECTOR_BYTES + idx * 4) as u64,
            &timestamp.to_be_bytes(),
            WriteFaultPoint::Header,
        )?;
        Ok(())
    }

    /// Rewrite a slot's old header words after a failed patch. Normally
    /// the restore lands (the triggering fault is already consumed); a
    /// failure here is returned to the caller, which marks the slot
    /// `rollback_failed` — the in-memory tables still describe the old
    /// sectors, but the *disk* slot is unknown, so neither reads nor a
    /// later flush may treat it as healthy.
    fn restore_header_words(
        &mut self,
        idx: usize,
        offset: i32,
        timestamp: i32,
    ) -> Result<(), AnvilError> {
        self.patch_header_words_values(idx, offset, timestamp)
    }

    /// `pwrite` — write `data` at `pos` without moving the read/write
    /// cursor (vanilla's `FileChannel.write(ByteBuffer, long)`). A
    /// successful return means the bytes are in the page cache and
    /// visible to readers/reopen — *not* that they are crash-durable:
    /// durability requires an fsync (`sync()`/`close()`), which the
    /// healthy write path deliberately does not add per chunk.
    fn write_at(&mut self, pos: u64, data: &[u8], point: WriteFaultPoint) -> Result<(), AnvilError> {
        self.fault_gate(point)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.write_all_at(data, pos)?;
        }
        #[cfg(not(unix))]
        {
            self.file.seek(SeekFrom::Start(pos))?;
            self.file.write_all(data)?;
        }
        Ok(())
    }

    /// `close`'s tail padding, without the close (`RegionFile`):
    /// extend the file to a sector boundary.
    fn pad_to_sector(&mut self) -> Result<(), AnvilError> {
        let size = self.file.metadata()?.len() as usize;
        let padded = size_to_sectors(size) * SECTOR_BYTES;
        if size != padded {
            self.file.seek(SeekFrom::Start((padded - 1) as u64))?;
            self.file.write_all(&[0])?;
        }
        Ok(())
    }

    /// `RegionFile.flush` (`RegionFile` → `file.force(true)`):
    /// fsync the open handle without closing it — `RegionFileStorage.flush`
    /// syncs every cached region this way (`IOWorker.synchronize`), so the
    /// handle and its parsed header survive the flush. `sync_data` flushes
    /// the data plus the metadata a data read needs (the file length);
    /// padding to a sector boundary stays a `close` job, exactly like
    /// vanilla (`close`, `RegionFile`).
    pub fn sync(&mut self) -> Result<(), AnvilError> {
        self.file.sync_data()?;
        Ok(())
    }

    /// `clear` — drop the chunk slot and free its sectors.
    ///
    /// The header patch lands before anything in memory changes: a failed
    /// patch restores the old words on disk and leaves the chunk fully
    /// readable (and retryable) — unless the restore itself fails, in
    /// which case the slot is marked `rollback_failed` (sectors stay
    /// allocated, reads/writes refuse until redo replay) and the combined
    /// error is returned. The `.mcc` unlink runs last — and also
    /// for an already-absent slot, so a clear whose unlink failed after
    /// the header committed can be retried to completion.
    pub fn clear(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        // Clearing destroys the stored entry; a malformed slot's bytes are
        // repair evidence and stay put.
        self.admit_write(pos)?;
        let idx = Self::offset_index(pos);
        let offset = self.offsets[idx];
        if offset != 0 {
            let old_timestamp = self.timestamps[idx];
            let new_timestamp = self.timestamp_value();
            if let Err(e) = self.patch_header_words_values(idx, 0, new_timestamp) {
                return Err(match self.restore_header_words(idx, offset, old_timestamp) {
                    Ok(()) => e,
                    Err(re) => {
                        self.rollback_failed[idx] = true;
                        Self::rollback_combined(&e, &format!("header word restore: {re}"))
                    }
                });
            }
            self.offsets[idx] = 0;
            self.timestamps[idx] = new_timestamp;
            self.used.free(get_sector_number(offset), get_num_sectors(offset));
        }
        // Header first, then the stream unlink (+ directory flush):
        // a crash between them orphans the `.mcc`, never a slot that
        // references a deleted stream. Removal failures propagate.
        self.remove_external_durable(pos)
    }

    /// `close` — pad to a full sector + sync (RegionFile).
    pub fn close(mut self) -> Result<(), AnvilError> {
        self.pad_to_sector()?;
        self.file.sync_all()?;
        Ok(())
    }
}

/// `RegionFileStorage.regionCache` (`RegionFileStorage,
/// 62-71`): one LRU of open region handles per directory, capped at
/// [`Self::CAP`]. Opening beyond the cap closes the least-recently-used
/// handle (`removeLast` + `close`, which pads and fsyncs it,
/// `RegionFile`); `sync_all`/`close_all` keep the handles for
/// the next access instead of cycling them.
///
/// Owns the `dir` the handles live under so every owner of a private
/// region set (chunkio/entityio workers, `ChunkStore`, the pregen export)
/// shares the "one `RegionFile` per file, one writer at a time" rule.
use std::sync::atomic::AtomicUsize;

static DEFAULT_REGION_CACHE_CAP: AtomicUsize = AtomicUsize::new(RegionCache::CAP);

pub struct RegionCache {
    dir: PathBuf,
    files: FxHashMap<(i32, i32), RegionFile>,
    /// Oldest → newest access (eviction victim is `pop_front`), vanilla's
    /// `getAndMoveToFirst`/`removeLast` over its linked map.
    recency: VecDeque<(i32, i32)>,
    cap: usize,
}

impl RegionCache {
    /// `MAX_CACHE_SIZE` (`RegionFileStorage`).
    pub const CAP: usize = 256;

    /// Set the default cache capacity for newly created [`RegionCache`]
    /// instances (Paper `paper-global.misc.region-file-cache-size`).
    pub fn set_default_cap(cap: usize) {
        DEFAULT_REGION_CACHE_CAP.store(cap.max(1), Ordering::Relaxed);
    }

    /// Current default capacity used by [`RegionCache::new`].
    pub fn default_cap() -> usize {
        DEFAULT_REGION_CACHE_CAP.load(Ordering::Relaxed).max(1)
    }

    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_cap(dir, Self::default_cap())
    }

    pub fn with_cap(dir: impl Into<PathBuf>, cap: usize) -> Self {
        Self {
            dir: dir.into(),
            files: FxHashMap::default(),
            recency: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    fn touch(&mut self, key: (i32, i32)) {
        if let Some(i) = self.recency.iter().position(|k| *k == key) {
            self.recency.remove(i);
        }
        self.recency.push_back(key);
    }

    /// `getRegionFile`: cached handle (`getAndMoveToFirst`), else open (or
    /// create) the file and insert it MRU, evicting the LRU handle at the
    /// cap (`cache` + `removeLast().close()`). `Ok(None)` = the file does
    /// not exist, `create` was not asked for, and no handle is cached.
    pub fn get_or_open(
        &mut self,
        key: (i32, i32),
        create: bool,
    ) -> Result<Option<&mut RegionFile>, AnvilError> {
        if self.files.contains_key(&key) {
            self.touch(key);
            return Ok(self.files.get_mut(&key));
        }
        let path = self.dir.join(format!("r.{}.{}.mca", key.0, key.1));
        if !create && !path.try_exists()? {
            return Ok(None);
        }
        let rf = RegionFile::open(&path, &self.dir, create)?;
        self.files.insert(key, rf);
        self.recency.push_back(key);
        while self.files.len() > self.cap {
            let Some(victim) = self.recency.pop_front() else {
                break;
            };
            if let Some(rf) = self.files.remove(&victim) {
                // Eviction is a durability boundary like `sync_all`: the
                // victim is padded + synced, then the containing directory
                // is flushed (covers the victim's own file creation and
                // any `.mcc` renames/unlinks inside it). Errors propagate
                // instead of being logged away; the victim handle stays
                // dropped and the new handle stays cached for a retry.
                rf.close()?;
                self.sync_dirs()?;
            }
        }
        Ok(self.files.get_mut(&key))
    }

    /// Flush this cache's region directory, then its parent (so creation
    /// of the region directory itself is durable). Errors propagate.
    fn sync_dirs(&self) -> Result<(), AnvilError> {
        sync_dir(&self.dir)?;
        if let Some(parent) = self.dir.parent() {
            if !parent.as_os_str().is_empty() {
                sync_dir(parent)?;
            }
        }
        Ok(())
    }

    /// `flush` (`RegionFileStorage`): `sync_data` every
    /// open handle — the files stay open, unpadded (close pads). Then
    /// flush the containing directory (and its parent, for a newly
    /// created region directory) so file creations, `.mcc` renames and
    /// `.mcc` deletions are durable too. Sync errors propagate.
    pub fn sync_all(&mut self) -> Result<(), AnvilError> {
        for rf in self.files.values_mut() {
            rf.sync()?;
        }
        self.sync_dirs()
    }

    /// Drop the cached handle for `pos`'s region, closing it (pad +
    /// `sync_all`) and flushing the directory, so the next access
    /// re-opens the file from disk. Use when a cached handle may be
    /// stale (external truncation/replacement observed). No cached
    /// handle is a no-op; no file is created. The handle is removed
    /// before closing, so even on error the stale handle is gone.
    pub fn invalidate(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        if let Some(rf) = self.files.remove(&key) {
            self.recency.retain(|k| *k != key);
            rf.close()?;
            self.sync_dirs()?;
        }
        Ok(())
    }

    /// Pre-vote admission for a checkpoint batch: if `pos`'s region file
    /// already exists, check its slot exactly as a write would
    /// (`RegionFile::admit_write` — malformed header word, or an unchecked
    /// slot whose framing length is invalid, refuses). An absent file is
    /// admitted with no side effects: nothing is created and no handle is
    /// cached. This never writes to disk; it only refuses to let a
    /// not-yet-committed checkpoint vote overwrite an already-corrupt
    /// entry by surprise. Normal quarantine semantics are unchanged.
    pub fn admit_checkpoint(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let Some(rf) = self.get_or_open(key, false)? else {
            return Ok(());
        };
        rf.admit_write(pos)
    }

    /// Prepare `pos`'s slot for replay of a *checksummed, committed* redo
    /// record only — never call this for ordinary saves (normal writes to
    /// malformed slots stay fail-closed/quarantined).
    ///
    /// - Nonexistent region file, 0-byte file, or absent slot (including
    ///   entity tombstones): no-op `Ok`, nothing created.
    /// - Torn slot (malformed/invalid header word, or ZERO/EOF/truncated
    ///   data sector, or invalid framing length): only that slot's header
    ///   word is zeroed on disk, its sectors freed, and its stale `.mcc`
    ///   (if any) removed durably. Every other header word and healthy
    ///   chunk is left byte-identical.
    /// - Newly created short header (file shorter than 8 KiB but present):
    ///   the file is zero-extended to 8 KiB (existing prefix bytes are
    ///   preserved, never blindly zeroed), synced, and then handled as
    ///   above — so words in the preserved prefix that claim sectors past
    ///   EOF become malformed and only the redo target among them is
    ///   cleared; all other words stay as found, fail-closed.
    /// - Healthy slot: untouched (the following normal write replaces it).
    ///
    /// If a cached handle may predate an external replacement/truncation
    /// of a full-size file, call [`Self::invalidate`] first; this method
    /// itself drops a stale cached handle only for the nonexistent and
    /// short-header cases, where the on-disk file no longer matches it.
    pub fn prepare_replay(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let path = self.dir.join(format!("r.{}.{}.mca", key.0, key.1));
        if !path.try_exists()? {
            // Tombstone/nonexistent target: nothing to prepare. Drop any
            // stale cached handle for the vanished file without writing
            // through it.
            if self.files.remove(&key).is_some() {
                self.recency.retain(|k| *k != key);
            }
            return Ok(());
        }
        let len = std::fs::metadata(&path)?.len();
        if len > 0 && len < HEADER_BYTES as u64 {
            if self.files.remove(&key).is_some() {
                self.recency.retain(|k| *k != key);
            }
            {
                let f = OpenOptions::new().read(true).write(true).open(&path)?;
                f.set_len(HEADER_BYTES as u64)?;
                f.sync_all()?;
            }
            self.sync_dirs()?;
        }
        let Some(rf) = self.get_or_open(key, false)? else {
            return Ok(());
        };
        rf.prepare_replay_slot(pos)
    }

    /// `close` (`RegionFileStorage`): pad + `sync_all` + drop
    /// every handle, emptying the cache. Errors are logged, as the old
    /// `close_all` drain did (this signature cannot return them; callers
    /// that need propagation use `sync_all`/`invalidate`).
    pub fn close_all(&mut self) {
        for (_, rf) in self.files.drain() {
            if let Err(e) = rf.close() {
                tracing::warn!("region close failed: {e}");
            }
        }
        self.recency.clear();
        if let Err(e) = self.sync_dirs() {
            tracing::warn!("region dir sync on close_all failed: {e}");
        }
    }

    /// Open handles right now (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// The directory every cached handle's `r.<x>.<z>.mca` lives under.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Decompress one chunk payload into `out`, reusing `zlib`'s inflater state
/// for the default (`VERSION_DEFLATE`) form. Version 3 (uncompressed)
/// borrows `data` straight — no copy. `out` is returned by reference so
/// version 3 can alias `data` instead.
fn decompress_into<'a>(
    data: &'a [u8],
    version: u8,
    out: &'a mut Vec<u8>,
    zlib: &mut flate2::Decompress,
) -> Result<&'a [u8], AnvilError> {
    match version {
        1 => {
            out.clear();
            // A decode failure of bytes already read from disk is corrupt
            // data, not a transient I/O error — classification matters:
            // transient must never quarantine, corrupt must.
            GzDecoder::new(data)
                .read_to_end(out)
                .map_err(|e| AnvilError::Corrupt(format!("gzip inflate: {e}")))?;
            Ok(out)
        }
        2 => {
            inflate_zlib(zlib, data, out)
                .map_err(|e| AnvilError::Corrupt(format!("zlib inflate: {e}")))?;
            Ok(out)
        }
        3 => Ok(data),
        4 => {
            decompress_lz4_into(data, out)?;
            Ok(out)
        }
        127 => Err(AnvilError::Unsupported(
            "custom region compression (127) is unsupported".into(),
        )),
        v => Err(AnvilError::Unsupported(format!("unknown compression id {v}"))),
    }
}

/// Reusable per-worker stream decompressor for raw chunk streams read by
/// [`RegionFile::read_raw_chunk_stream`].
pub struct StreamDecompressor {
    buf: Vec<u8>,
    zlib: flate2::Decompress,
}

impl StreamDecompressor {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            zlib: flate2::Decompress::new(true),
        }
    }

    pub fn decompress<'a>(&'a mut self, data: &'a [u8], version: u8) -> Result<&'a [u8], AnvilError> {
        decompress_into(data, version, &mut self.buf, &mut self.zlib)
    }
}

impl Default for StreamDecompressor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
fn decompress(data: &[u8], version: u8) -> Result<Vec<u8>, AnvilError> {
    let mut out = Vec::new();
    let mut scratch_zlib = flate2::Decompress::new(true);
    Ok(decompress_into(data, version, &mut out, &mut scratch_zlib)?.to_vec())
}

/// `InflaterInputStream.read` over the whole input, mirroring
/// `flate2::zio::read`'s semantics on a single non-resizable buffer:
/// `InvalidInput` on a corrupt stream, `UnexpectedEof` when the stream is
/// incomplete, trailing bytes ignored once the stream ends. `zlib` is reset
/// and reused (same backend and level handling as `ZlibDecoder::new`).
fn inflate_zlib(
    zlib: &mut flate2::Decompress,
    data: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), std::io::Error> {
    use flate2::{FlushDecompress, Status};
    zlib.reset(true);
    out.clear();
    out.reserve(data.len().saturating_mul(3).max(64 * 1024));
    let mut input = data;
    loop {
        if out.capacity() - out.len() < 64 * 1024 {
            out.reserve(128 * 1024);
        }
        let (before_in, before_out) = (zlib.total_in(), zlib.total_out());
        let status = zlib
            .decompress_vec(input, out, FlushDecompress::None)
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "corrupt deflate stream")
            })?;
        let consumed = (zlib.total_in() - before_in) as usize;
        let produced = (zlib.total_out() - before_out) as usize;
        input = &input[consumed..];
        match status {
            Status::Ok | Status::BufError => {
                if produced == 0 {
                    if consumed == 0 {
                        return Err(if input.is_empty() {
                            // `zio::read` at EOF: "incomplete deflate stream".
                            std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "incomplete deflate stream",
                            )
                        } else {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "corrupt deflate stream",
                            )
                        });
                    }
                }
            }
            Status::StreamEnd => return Ok(()),
        }
    }
}

/// `LZ4BlockInputStream` decode — see module docs for the format.
fn decompress_lz4_into(data: &[u8], out: &mut Vec<u8>) -> Result<(), AnvilError> {
    out.clear();
    let mut p = 0usize;
    loop {
        if p >= data.len() {
            break; // EOF without stop block is tolerated at EOF boundary
        }
        if data.len() - p < LZ4_HEADER_LEN {
            return Err(AnvilError::Corrupt("lz4 block header truncated".into()));
        }
        if &data[p..p + 8] != LZ4_MAGIC {
            return Err(AnvilError::Corrupt("lz4 block magic mismatch".into()));
        }
        let token = data[p + 8];
        let method = token & 0xF0;
        let compressed_len = i32::from_le_bytes(data[p + 9..p + 13].try_into().unwrap());
        let original_len = i32::from_le_bytes(data[p + 13..p + 17].try_into().unwrap());
        let check = i32::from_le_bytes(data[p + 17..p + 21].try_into().unwrap());
        // Negative lengths, and lengths past the block size the token's level
        // names (`1 << (10 + level)`), are corrupt. They are rejected before any
        // cast or allocation; `LZ4BlockInputStream` bounds the same way.
        let (Ok(compressed_len), Ok(original_len)) =
            (usize::try_from(compressed_len), usize::try_from(original_len))
        else {
            return Err(AnvilError::Corrupt("lz4 negative block length".into()));
        };
        if original_len > 1usize << (10 + usize::from(token & 0x0F)) {
            return Err(AnvilError::Corrupt("lz4 block longer than its block size".into()));
        }
        p += LZ4_HEADER_LEN;
        if original_len == 0 && compressed_len == 0 {
            break; // stop block
        }
        if compressed_len > data.len() - p {
            return Err(AnvilError::Corrupt("lz4 block truncated".into()));
        }
        let block = &data[p..p + compressed_len];
        p += compressed_len;
        let decoded;
        let bytes = match method {
            LZ4_METHOD_RAW => {
                if compressed_len != original_len {
                    return Err(AnvilError::Corrupt("lz4 raw length mismatch".into()));
                }
                block
            }
            LZ4_METHOD_LZ4 => {
                decoded = lz4_flex::block::decompress(block, original_len)
                    .map_err(|e| AnvilError::Corrupt(format!("lz4 decompress: {e}")))?;
                if decoded.len() != original_len {
                    return Err(AnvilError::Corrupt("lz4 original length mismatch".into()));
                }
                decoded.as_slice()
            }
            _ => return Err(AnvilError::Corrupt("lz4 unknown method".into())),
        };
        // Raw blocks carry the same checksum as compressed ones.
        if xxhash_rust::xxh32::xxh32(bytes, XXHASH_SEED) as i32 != check {
            return Err(AnvilError::Corrupt("lz4 checksum mismatch".into()));
        }
        out.extend_from_slice(bytes);
    }
    Ok(())
}
/// `LZ4BlockOutputStream` encoder (used only if a caller explicitly requests
/// lz4 writes; `write_chunk` always uses zlib like vanilla default).
pub fn compress_lz4_stream(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in data.chunks(LZ4_BLOCK_SIZE) {
        let check = xxhash_rust::xxh32::xxh32(chunk, XXHASH_SEED) as i32;
        let compressed = lz4_flex::block::compress(chunk);
        let (method, payload) = if compressed.len() >= chunk.len() {
            (LZ4_METHOD_RAW, chunk.to_vec())
        } else {
            (LZ4_METHOD_LZ4, compressed)
        };
        out.extend_from_slice(LZ4_MAGIC);
        out.push(method | LZ4_BLOCK_SIZE_LOG2);
        out.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        out.extend_from_slice(&(chunk.len() as i32).to_le_bytes());
        out.extend_from_slice(&check.to_le_bytes());
        out.extend_from_slice(&payload);
    }
    // Terminating empty block.
    out.extend_from_slice(LZ4_MAGIC);
    out.push(LZ4_METHOD_RAW | LZ4_BLOCK_SIZE_LOG2);
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out
}

/// Environment variable read once to pick the region-save zlib level (`0..=9`).
pub const REGION_ZLIB_LEVEL_ENV: &str = "BEICHEN_REGION_ZLIB_LEVEL";
/// Default region-save zlib level: level 3 cuts deflate CPU by ~45% over
/// level 6 with <2% disk overhead while remaining 100% standard zlib (all
/// vanilla and BeichenMC readers inflate any level 0..=9).
pub const DEFAULT_REGION_ZLIB_LEVEL: u32 = 3;
const REGION_LEVEL_UNSET: u8 = u8::MAX;
static REGION_ZLIB_LEVEL: AtomicU8 = AtomicU8::new(REGION_LEVEL_UNSET);

/// The zlib level region saves use. First call resolves
/// [`REGION_ZLIB_LEVEL_ENV`] (invalid values fall back to
/// [`DEFAULT_REGION_ZLIB_LEVEL`]); later calls are one relaxed atomic load.
#[inline]
pub fn region_zlib_level() -> u32 {
    let v = REGION_ZLIB_LEVEL.load(Ordering::Relaxed);
    if v != REGION_LEVEL_UNSET {
        return u32::from(v);
    }
    let l = std::env::var(REGION_ZLIB_LEVEL_ENV)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|l| *l <= 9)
        .unwrap_or(DEFAULT_REGION_ZLIB_LEVEL);
    REGION_ZLIB_LEVEL.store(l as u8, Ordering::Relaxed);
    l
}

/// Override the region-save zlib level (clamped to `9`). Applies to chunks
/// written after the call; already-written chunks are untouched.
pub fn set_region_zlib_level(level: u32) {
    REGION_ZLIB_LEVEL.store(level.min(9) as u8, Ordering::Relaxed);
}

/// Apply a profile-configured region-save zlib level unless the operator
/// explicitly set [`REGION_ZLIB_LEVEL_ENV`] in the process environment.
pub fn set_region_zlib_level_default(level: u32) {
    if std::env::var_os(REGION_ZLIB_LEVEL_ENV).is_some() {
        let _ = region_zlib_level();
        return;
    }
    set_region_zlib_level(level);
}

// Whole-buffer RFC 1950 zlib compressor (`libdeflater`) reused per thread:
// 2.2x-3.0x faster than streaming `zlib-rs` with identical standard `.mca` framing.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn libdeflate_level(want: u32) -> CompressionLvl {
    CompressionLvl::new(want.min(12) as i32).unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static REGION_COMPRESSOR: std::cell::RefCell<(u32, Compressor)> = {
        let level = region_zlib_level();
        std::cell::RefCell::new((level, Compressor::new(libdeflate_level(level))))
    };
    static ENCODE_ZLIB_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(Vec::with_capacity(64 * 1024));
}

fn compress_zlib(data: &[u8]) -> Vec<u8> {
    compress_zlib_at(data, region_zlib_level())
}

#[cfg(not(target_arch = "wasm32"))]
fn compress_zlib_at(data: &[u8], want: u32) -> Vec<u8> {
    REGION_COMPRESSOR.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (applied, comp) = &mut *guard;
        if want != *applied {
            *comp = Compressor::new(libdeflate_level(want));
            *applied = want;
        }
        let max_len = comp.zlib_compress_bound(data.len());
        ENCODE_ZLIB_SCRATCH.with(|sc| {
            let mut scratch = sc.borrow_mut();
            if scratch.len() < max_len {
                scratch.resize(max_len, 0);
            }
            let written = comp
                .zlib_compress(data, &mut scratch[..max_len])
                .expect("libdeflater zlib_compress_bound is always sufficient");
            let out = scratch[..written].to_vec();
            if scratch.capacity() > 1024 * 1024 {
                *scratch = Vec::with_capacity(64 * 1024);
            }
            out
        })
    })
}

#[cfg(target_arch = "wasm32")]
fn compress_zlib_at(data: &[u8], want: u32) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(want.min(9)));
    enc.write_all(data).expect("zlib compress");
    enc.finish().expect("zlib finish")
}

/// Compress `data` directly into `out` prefixed with the 5-byte Anvil chunk header
/// (4-byte big-endian `compressed.len() + 1`, 1-byte `write_version`), reusing `out`'s
/// allocation with zero intermediate copies.
#[cfg(not(target_arch = "wasm32"))]
fn compress_zlib_framed_into(data: &[u8], write_version: u8, want: u32, out: &mut Vec<u8>) {
    REGION_COMPRESSOR.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (applied, comp) = &mut *guard;
        if want != *applied {
            *comp = Compressor::new(libdeflate_level(want));
            *applied = want;
        }
        let max_len = comp.zlib_compress_bound(data.len());
        out.clear();
        out.resize(CHUNK_HEADER_SIZE + max_len, 0);
        out[4] = write_version;
        let written = comp
            .zlib_compress(data, &mut out[CHUNK_HEADER_SIZE..])
            .expect("libdeflater zlib_compress_bound is always sufficient");
        out.truncate(CHUNK_HEADER_SIZE + written);
        let stream_len = (written + 1) as i32;
        out[0..4].copy_from_slice(&stream_len.to_be_bytes());
    });
}

#[cfg(target_arch = "wasm32")]
fn compress_zlib_framed_into(data: &[u8], write_version: u8, want: u32, out: &mut Vec<u8>) {
    let compressed = compress_zlib_at(data, want);
    out.clear();
    let stream_len = (compressed.len() + 1) as i32;
    out.extend_from_slice(&stream_len.to_be_bytes());
    out.push(write_version);
    out.extend_from_slice(&compressed);
}

/// `RegionFileStorage`-style facade: `open` on the world dir (or the
/// dimension dir / region dir itself), `load`/`save` by `ChunkPos`.
/// Blocking I/O — call from a worker pool, never the tick thread.
///
/// The store is bound to one dimension's `HeightRange`: chunks read
/// back from its regions are built at that range's section count, and
/// saves write the matching `yPos`/section list.
pub struct ChunkStore {
    region_dir: PathBuf,
    /// Dimension key this store was opened for (`minecraft:overworld`
    /// via [`Self::open`]); diagnostic only.
    dimension: String,
    range: crate::chunk::HeightRange,
    files: RegionCache,
    /// Propagated to every region file this store writes through
    /// (`RegionFile::set_fixed_timestamp`).
    fixed_timestamp: Option<i32>,
    /// Read buffers + zlib inflater reused across `load` calls.
    scratch: ReadScratch,
}

/// Resolve an Anvil store for either a world root or a dimension directory.
/// A populated legacy store takes precedence over an empty modern directory.
/// A fresh 26.4 world already has its dimension directory but no .mca files.
pub fn storage_subdir(dir: &Path, dimension: &str, store: &str) -> PathBuf {
    let (ns, path) = dimension.split_once(':').unwrap_or(("minecraft", dimension));
    let local = dir.join(store);
    let nested = dir.join("dimensions").join(ns).join(path);
    let modern = nested.join(store);
    for candidate in [&local, &modern, dir] {
        if std::fs::read_dir(candidate).is_ok_and(|mut entries| {
            entries.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|ext| ext == "mca")))
        }) {
            return candidate.to_path_buf();
        }
    }
    if nested.is_dir() && !dir.join("region").is_dir() { modern } else { local }
}

impl ChunkStore {
    /// Resolve the region directory for a world/dimension directory:
    /// `<dir>/region` if present, else the 26.1 world dir itself
    /// (`<world>/dimensions/minecraft/overworld/region`), else `<dir>` when
    /// it directly contains `.mca` files. `range` is the level's
    /// `HeightRange` (from its `DimensionType`).
    pub fn open(world_dir: impl AsRef<Path>, range: crate::chunk::HeightRange) -> Result<Self, AnvilError> {
        Self::open_dimension(world_dir, range, "minecraft:overworld")
    }

    /// [`Self::open`] for an explicit dimension (`minecraft:the_nether` /
    /// `minecraft:the_end`); the world dir layout is
    /// `<world>/dimensions/<ns>/<path>/region` (`WorldDimensions`).
    pub fn open_dimension(
        world_dir: impl AsRef<Path>,
        range: crate::chunk::HeightRange,
        dimension: &str,
    ) -> Result<Self, AnvilError> {
        let region_dir = storage_subdir(world_dir.as_ref(), dimension, "region");
        Ok(Self {
            files: RegionCache::new(region_dir.clone()),
            region_dir,
            dimension: dimension.to_string(),
            range,
            fixed_timestamp: None,
            scratch: ReadScratch::new(),
        })
    }

    /// Write the region header timestamp tables deterministically
    /// (`Some(epoch seconds)`; `None` = wall clock, as vanilla) — see
    /// [`RegionFile::set_fixed_timestamp`]. Call before the first save.
    pub fn set_fixed_timestamp(&mut self, epoch_seconds: Option<i32>) {
        self.fixed_timestamp = epoch_seconds;
    }

    pub fn region_dir(&self) -> &Path {
        &self.region_dir
    }

    /// The dimension key this store was opened for.
    pub fn dimension(&self) -> &str {
        &self.dimension
    }

    /// [`Self::load`] with the typed outcome: a clean miss can never be
    /// confused with a present-but-unreadable entry. Prefer this on any
    /// path that might generate over a miss.
    pub fn load_outcome(&mut self, pos: ChunkPos) -> TerrainReadOutcome {
        match self.load(pos) {
            Ok(Some(chunk)) => TerrainReadOutcome::Loaded(chunk),
            Ok(None) => TerrainReadOutcome::CleanMiss,
            Err(e) => TerrainReadOutcome::Failed(TerrainFailure::new(
                pos,
                e.terrain_category(),
                e.to_string(),
                self.region_dir.join(format!("r.{}.{}.mca", pos.x >> 5, pos.z >> 5)),
            )),
        }
    }

    /// `load` — `Ok(None)` when the chunk isn't stored. Reads into the
    /// store's scratch (sector buffer, payload buffer, shared zlib inflater)
    /// and decodes through [`crate::chunk_from_nbt_bytes`]'s streaming reader.
    /// Fails closed ([`AnvilError::FutureVersion`]) on a `DataVersion` newer
    /// than this build understands — datafixers only rewrite older data.
    pub fn load(&mut self, pos: ChunkPos) -> Result<Option<Chunk>, AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let Some(rf) = self.files.get_or_open(key, false)? else {
            return Ok(None);
        };
        let Some(bytes) = rf.read_chunk(pos, &mut self.scratch)? else {
            return Ok(None);
        };
        decode_stored_chunk(bytes, self.range, pos).map(Some)
    }

    /// Read a stored chunk's compression codec byte and raw compressed payload
    /// without decompressing. Pair with [`Self::decode_compressed`] to decode
    /// reloaded chunk batches across worker threads.
    pub fn read_compressed(&mut self, pos: ChunkPos) -> Result<Option<(u8, Vec<u8>)>, AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let Some(rf) = self.files.get_or_open(key, false)? else {
            return Ok(None);
        };
        rf.read_raw_chunk_stream(pos, &mut self.scratch)
    }

    /// Decompress and NBT-decode a raw chunk payload produced by
    /// [`Self::read_compressed`]. Pure over inputs, using a thread-local
    /// `ReadScratch` so batches decode in parallel without lock contention.
    pub fn decode_compressed(
        version: u8,
        compressed: &[u8],
        range: crate::chunk::HeightRange,
        pos: ChunkPos,
    ) -> Result<Chunk, AnvilError> {
        thread_local! {
            static DECODE_SCRATCH: std::cell::RefCell<ReadScratch> =
                std::cell::RefCell::new(ReadScratch::new());
        }
        DECODE_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let ReadScratch { payload, zlib, .. } = &mut *scratch;
            let bytes = decompress_into(compressed, version, payload, zlib)?;
            decode_stored_chunk(bytes, range, pos)
        })
    }

    /// Build an old-chunk bitmap in Anvil slot order (Z * 32 + X).
    ///
    /// The scan opens one handle and reads every slot's current offset
    /// from disk. Do not use the store's cached writer headers: a concurrent
    /// rewrite can move a chunk and reuse its old sectors during the scan.
    pub fn scan_blending(&self, rx: i32, rz: i32) -> [bool; SECTOR_INTS] {
        let mut bits = [false; SECTOR_INTS];
        let path = self.region_dir.join(format!("r.{rx}.{rz}.mca"));
        let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else {
            return bits;
        };
        let mut scratch = ReadScratch::new();
        for (i, bit) in bits.iter_mut().enumerate() {
            let pos = ChunkPos::new(rx * 32 + (i % 32) as i32, rz * 32 + (i / 32) as i32);
            if let Ok(Some(bytes)) = RegionFile::read_chunk_fresh(&mut file, &self.region_dir, pos, &mut scratch) {
                *bit = crate::nbt_conv::chunk_bytes_have_blending(bytes, self.range);
            }
        }
        bits
    }

    /// `save` — serialize NBT + zlib + sector write; clears the dirty flag.
    /// Serialize `chunk` to NBT and zlib-compress it at the canonical region level.
    /// Pure over `&Chunk`, so callers can encode chunks in parallel and write them in
    /// deterministic order via [`Self::save_compressed`].
    pub fn encode_chunk_compressed(chunk: &Chunk) -> Result<Vec<u8>, AnvilError> {
        thread_local! {
            static ENCODE_NBT_SCRATCH: std::cell::RefCell<Vec<u8>> =
                std::cell::RefCell::new(Vec::with_capacity(64 * 1024));
        }
        ENCODE_NBT_SCRATCH.with(|cell| {
            let mut payload = cell.borrow_mut();
            write_chunk_nbt_bytes(chunk, &mut payload)
                .map_err(|e| AnvilError::Nbt(format!("{e}")))?;
            Ok(compress_zlib(&payload))
        })
    }

    /// Persist an already-compressed chunk payload produced by [`Self::encode_chunk_compressed`].
    pub fn save_compressed(
        &mut self,
        pos: ChunkPos,
        compressed: &[u8],
    ) -> Result<(), AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let rf = self.files.get_or_open(key, true)?.expect("create=true always yields a file");
        rf.set_fixed_timestamp(self.fixed_timestamp);
        rf.write_compressed_chunk(pos, compressed)
    }

    /// Persist a batch of already-compressed chunk payloads grouped by region
    /// file in deterministic first-seen region order, preserving input chunk
    /// order within each region so `.mca` sector layout stays bit-identical.
    pub fn save_compressed_batch(
        &mut self,
        chunks: &[(ChunkPos, &[u8])],
    ) -> Result<(), AnvilError> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut order: Vec<(i32, i32)> = Vec::new();
        let mut by_region: FxHashMap<(i32, i32), Vec<(ChunkPos, &[u8])>> = FxHashMap::default();
        for &(pos, bytes) in chunks {
            let key = (pos.x >> 5, pos.z >> 5);
            by_region
                .entry(key)
                .or_insert_with(|| {
                    order.push(key);
                    Vec::new()
                })
                .push((pos, bytes));
        }
        for key in order {
            if let Some(group) = by_region.remove(&key) {
                let rf = self
                    .files
                    .get_or_open(key, true)?
                    .expect("create=true always yields a file");
                rf.set_fixed_timestamp(self.fixed_timestamp);
                rf.write_compressed_batch(&group)?;
            }
        }
        Ok(())
    }

    pub fn save(&mut self, chunk: &mut Chunk) -> Result<(), AnvilError> {
        let compressed = Self::encode_chunk_compressed(chunk)?;
        self.save_compressed(chunk.pos, &compressed)?;
        chunk.set_dirty(false);
        Ok(())
    }

    /// Flush OS buffers for all open region files (`RegionFileStorage.
    /// flush`: `sync_data`, handles stay open, no padding — `close` pads).
    pub fn flush(&mut self) -> Result<(), AnvilError> {
        self.files.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_zlib_streams_match_fresh_encoders() {
        let varied: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(8191) % 251) as u8).collect();
        // Alternating sizes/content checks that reset retains no dictionary,
        // input, checksum or finish state from the preceding chunk.
        for data in [varied.as_slice(), &[], &[0; 4096], &varied[..31], varied.as_slice()] {
            let mut fresh = Compressor::new(libdeflate_level(DEFAULT_REGION_ZLIB_LEVEL));
            let mut expected = vec![0u8; fresh.zlib_compress_bound(data.len())];
            let n = fresh.zlib_compress(data, &mut expected).unwrap();
            expected.truncate(n);
            let actual = compress_zlib_at(data, DEFAULT_REGION_ZLIB_LEVEL);
            assert_eq!(actual, expected);
            assert_eq!(decompress(&actual, DEFAULT_VERSION).unwrap(), data);
        }
    }

    /// The default region level is level 3, and a re-levelled thread-local
    /// encoder matches a fresh one at every level while every level inflates
    /// back to the input via standard RFC 1950 zlib (`flate2`/`zlib-rs`).
    #[test]
    fn region_level_default_is_canonical_and_levels_roundtrip() {
        assert_eq!(DEFAULT_REGION_ZLIB_LEVEL, 3);
        let varied: Vec<u8> = (0..120_000u32).map(|i| (i.wrapping_mul(8191) % 251) as u8 ^ (i >> 9) as u8).collect();
        let mut len = std::collections::HashMap::new();
        for level in [6u32, 1, 2, 9, 1, 0, 6] {
            let mut fresh = Compressor::new(libdeflate_level(level));
            let mut expected = vec![0u8; fresh.zlib_compress_bound(varied.len())];
            let n = fresh.zlib_compress(&varied, &mut expected).unwrap();
            expected.truncate(n);
            let actual = compress_zlib_at(&varied, level);
            assert_eq!(actual, expected, "level {level}");
            assert_eq!(decompress(&actual, DEFAULT_VERSION).unwrap(), varied, "level {level}");
            len.insert(level, actual.len());
        }
        assert!(len[&1] >= len[&6]);
        assert!(len[&0] > len[&6]);
    }

    #[test]
    fn lz4_roundtrip() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let compressed = compress_lz4_stream(&data);
        let mut back = Vec::new();
        decompress_lz4_into(&compressed, &mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn lz4_raw_block_rejects_bad_checksum() {
        let mut stream = compress_lz4_stream(&[42]);
        assert_eq!(stream[8] & 0xF0, LZ4_METHOD_RAW);
        stream[17] ^= 1;
        assert!(matches!(
            decompress_lz4_into(&stream, &mut Vec::new()),
            Err(AnvilError::Corrupt(msg)) if msg == "lz4 checksum mismatch"
        ));
    }

    #[test]
    fn bitmap_allocates_first_fit() {
        let mut b = RegionBitmap::default();
        b.force(0, 2);
        assert_eq!(b.allocate(2), 2);
        assert_eq!(b.allocate(1), 4);
        b.free(2, 1);
        assert_eq!(b.allocate(1), 2);
    }

    /// An out-of-bounds header slot must stay malformed forever: its word
    /// is preserved on disk (repair evidence — fail closed), reads and
    /// writes of that position refuse, and the sectors it claims stay
    /// reserved so a later write extending the region past them can never
    /// alias the stale claim.
    #[test]
    fn invalid_header_slot_cannot_alias_a_later_write() {
        let dir = std::env::temp_dir().join(format!("mc_world_invalid_header_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let existing = ChunkPos::new(0, 0);
        let live = ChunkPos::new(1, 0);
        let invalid = ChunkPos::new(2, 0);

        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(existing, b"existing").unwrap();
        rf.close().unwrap();

        // The file currently ends at sector 3. Slot `invalid` claims sector 4,
        // which is out of bounds until another chunk extends the file.
        let invalid_idx = RegionFile::offset_index(invalid);
        let bad_offset = ((4usize << 8) | 1) as i32;
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start((invalid_idx * 4) as u64)).unwrap();
        file.write_all(&bad_offset.to_be_bytes()).unwrap();
        drop(file);

        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(rf.offsets[invalid_idx], bad_offset, "retain the original word for batched writes");
        assert!(rf.malformed_slot(invalid), "the bad slot is remembered as malformed");
        assert!(!rf.has_chunk(invalid), "the bad slot is not a readable chunk");
        let mut scratch = ReadScratch::new();
        assert!(
            matches!(rf.read_chunk(invalid, &mut scratch), Err(AnvilError::MalformedHeader(_))),
            "reading a malformed slot fails closed, never a clean miss"
        );
        let before = std::fs::read(&path).unwrap();
        assert!(
            matches!(rf.write_chunk(invalid, b"overwrite"), Err(AnvilError::MalformedHeader(_))),
            "writing a malformed slot is refused"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "the refused write left every byte untouched");

        // Incompressible payload: exactly two sectors. Sector 4 is
        // reserved by the malformed claim, so the write lands elsewhere
        // and the stale on-disk word can never alias it.
        let mut x = 0x9E37_79B9u32;
        let payload: Vec<u8> = (0..5000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        assert_eq!(size_to_sectors(CHUNK_HEADER_SIZE + compress_zlib(&payload).len()), 2);
        rf.write_chunk(live, &payload).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let preserved = i32::from_be_bytes(bytes[invalid_idx * 4..invalid_idx * 4 + 4].try_into().unwrap());
        assert_eq!(preserved, bad_offset, "the malformed word is preserved on disk, untouched");
        let live_sector = get_sector_number(rf.offsets[RegionFile::offset_index(live)]);
        assert_ne!(live_sector, 4, "the later write must not claim the malformed slot's sector");
        drop(rf);

        let mut fresh = RegionFile::open(&path, &dir, false).unwrap();
        assert!(matches!(fresh.write_chunk(invalid, b"blind"), Err(AnvilError::MalformedHeader(_))));
        assert!(fresh.malformed_slot(invalid), "the malformed slot stays malformed after growth");
        assert!(!fresh.has_chunk(invalid), "the malformed slot never becomes a readable chunk");
        let mut scratch = ReadScratch::new();
        assert_eq!(fresh.read_chunk(live, &mut scratch).unwrap(), Some(payload.as_slice()));
        assert!(
            matches!(fresh.write_chunk(invalid, b"now valid"), Err(AnvilError::MalformedHeader(_))),
            "the malformed slot refuses writes on a fresh handle too"
        );
        assert_eq!(fresh.read_chunk(live, &mut scratch).unwrap(), Some(payload.as_slice()));
        fresh.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A bad header slot must not fail the open (the region's valid chunks
    /// stay readable), and must not be modified on disk either: the slot
    /// is zeroed in memory, remembered malformed, read/write refuse, and
    /// the on-disk word survives byte-identical for repair.
    #[test]
    fn malformed_header_slot_does_not_fail_open_and_preserves_bytes() {
        let dir = std::env::temp_dir().join(format!("mc_world_retire_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let valid = ChunkPos::new(0, 0);
        let invalid = ChunkPos::new(2, 0);

        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(valid, b"still readable").unwrap();
        rf.close().unwrap();
        let invalid_idx = RegionFile::offset_index(invalid);
        let bad_offset = ((9usize << 8) | 1) as i32;
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start((invalid_idx * 4) as u64)).unwrap();
        file.write_all(&bad_offset.to_be_bytes()).unwrap();
        drop(file);

        let mut rf = RegionFile::open(&path, &dir, false).expect("a malformed slot must not fail the open");
        assert!(rf.malformed_slot(invalid), "the bad slot is remembered as malformed");
        assert!(!rf.has_chunk(invalid), "the bad slot is not readable");
        let mut scratch = ReadScratch::new();
        assert_eq!(rf.read_chunk(valid, &mut scratch).unwrap(), Some(&b"still readable"[..]));
        assert!(
            matches!(rf.read_chunk(invalid, &mut scratch), Err(AnvilError::MalformedHeader(_))),
            "reading the malformed slot fails closed"
        );
        assert!(
            matches!(rf.clear(invalid), Err(AnvilError::MalformedHeader(_))),
            "clearing the malformed slot is refused: its bytes are repair evidence"
        );
        drop(rf);
        let bytes = std::fs::read(&path).unwrap();
        let on_disk = i32::from_be_bytes(bytes[invalid_idx * 4..invalid_idx * 4 + 4].try_into().unwrap());
        assert_eq!(on_disk, bad_offset, "the on-disk word is preserved byte-identical");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A region file shorter than its 8 KiB header table fails the open
    /// closed: trusting the zero-filled tail would read the region as
    /// empty and let the next save regenerate over live chunks.
    #[test]
    fn present_slot_without_status_or_with_wrong_coordinates_is_not_a_miss() {
        let pos = ChunkPos::new(1, 0);
        let range = crate::chunk::HeightRange::OVERWORLD;
        let mut bytes = Vec::new();
        mc_nbt::write_named("", &mc_nbt::Compound::new(), &mut bytes).unwrap();
        assert!(matches!(decode_stored_chunk(&bytes, range, pos), Err(AnvilError::InvalidChunk(_))));
        bytes.clear();
        let other = Chunk::new(ChunkPos::new(2, 0), range);
        crate::nbt_conv::write_chunk_nbt_bytes(&other, &mut bytes).unwrap();
        assert!(matches!(decode_stored_chunk(&bytes, range, pos), Err(AnvilError::InvalidChunk(_))));
    }

    #[test]
    fn truncated_region_header_fails_closed() {
        let dir = std::env::temp_dir().join(format!("mc_world_trunc_header_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        std::fs::write(&path, vec![0xABu8; 100]).unwrap();
        let err = RegionFile::open(&path, &dir, false).err().expect("truncated header");
        assert!(
            matches!(err, AnvilError::MalformedHeader(_)),
            "truncated header must be MalformedHeader, got {err:?}"
        );
        assert_eq!(err.terrain_category(), TerrainFailureCategory::CorruptHeader);
        assert_eq!(std::fs::read(&path).unwrap(), vec![0xABu8; 100], "the damaged file is untouched");
        // A zero-length file is a fresh region, not corruption.
        std::fs::write(&path, []).unwrap();
        RegionFile::open(&path, &dir, false).unwrap().close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Present-but-unreadable chunk entries (destroyed compressed stream,
    /// unknown compression id, zero framing length) read as typed
    /// failures — never as the `Ok(None)` clean miss that would let a
    /// caller generate over them.
    #[test]
    fn damaged_chunk_entry_is_typed_failure_never_a_miss() {
        let dir = std::env::temp_dir().join(format!("mc_world_damaged_entry_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let pos = ChunkPos::new(0, 0);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(pos, b"payload-bytes-for-the-chunk-entry").unwrap();
        rf.close().unwrap();
        assert_eq!(size_to_sectors(std::fs::metadata(&path).unwrap().len() as usize), 3);

        let sector2 = 2 * SECTOR_BYTES;
        let good = std::fs::read(&path).unwrap();
        let mut scratch = ReadScratch::new();

        // Destroyed zlib stream (payload bytes after the 5-byte header).
        let mut bad = good.clone();
        for b in &mut bad[sector2 + CHUNK_HEADER_SIZE..sector2 + 40] {
            *b = 0xFF;
        }
        std::fs::write(&path, &bad).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        let err = rf.read_chunk(pos, &mut scratch).unwrap_err();
        assert_eq!(err.terrain_category(), TerrainFailureCategory::CorruptCompressed, "got {err:?}");
        drop(rf);

        // Unknown compression id.
        let mut bad = good.clone();
        bad[sector2 + 4] = 99;
        std::fs::write(&path, &bad).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        let err = rf.read_chunk(pos, &mut scratch).unwrap_err();
        assert_eq!(err.terrain_category(), TerrainFailureCategory::UnsupportedCompression, "got {err:?}");
        drop(rf);

        // Zero framing length.
        let mut bad = good.clone();
        bad[sector2..sector2 + 4].copy_from_slice(&0i32.to_be_bytes());
        std::fs::write(&path, &bad).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        let err = rf.read_chunk(pos, &mut scratch).unwrap_err();
        assert_eq!(err.terrain_category(), TerrainFailureCategory::CorruptHeader, "got {err:?}");
        drop(rf);

        // Framing length past the allocated sectors.
        let mut bad = good.clone();
        bad[sector2..sector2 + 4].copy_from_slice(&i32::MAX.to_be_bytes());
        std::fs::write(&path, &bad).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        let err = rf.read_chunk(pos, &mut scratch).unwrap_err();
        assert_eq!(err.terrain_category(), TerrainFailureCategory::CorruptHeader, "got {err:?}");
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A chunk stamped with a `DataVersion` newer than this build must
    /// fail closed as unsupported instead of decoding by luck — and
    /// `load_outcome` carries the failure's coordinates, category and
    /// file for the quarantine record.
    #[test]
    fn newer_data_version_fails_closed_with_diagnostics() {
        let dir = std::env::temp_dir().join(format!("mc_world_future_ver_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let world_dir = dir.join("world");
        let region = world_dir.join("region");
        std::fs::create_dir_all(&region).unwrap();
        let pos = ChunkPos::new(3, -2);
        let chunk = Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
        let mut nbt = Vec::new();
        crate::nbt_conv::write_chunk_nbt_bytes(&chunk, &mut nbt).unwrap();
        let (_name, mut tag) = mc_nbt::read_named(&nbt).unwrap();
        tag.put_int("DataVersion", crate::nbt_conv::DATA_VERSION + 1000);
        let mut future = Vec::new();
        mc_nbt::write_named("", &tag, &mut future).unwrap();

        let rkey = (pos.x >> 5, pos.z >> 5);
        let rpath = region.join(format!("r.{}.{}.mca", rkey.0, rkey.1));
        RegionFile::open(&rpath, &region, true)
            .unwrap()
            .write_chunk(pos, &future)
            .unwrap();

        let mut store = ChunkStore::open(&world_dir, crate::chunk::HeightRange::OVERWORLD).unwrap();
        match store.load_outcome(pos) {
            TerrainReadOutcome::Failed(f) => {
                assert_eq!(f.pos, pos);
                assert_eq!(f.category, TerrainFailureCategory::UnsupportedDataVersion);
                assert!(f.category.is_permanent());
                assert_eq!(f.file, rpath);
                assert!(f.detail.contains("newer than supported"), "got {}", f.detail);
                assert!(f.detected_unix_seconds > 0);
            }
            _ => panic!("future DataVersion must fail closed"),
        }
        // Clean miss stays a clean miss, strictly apart from failures.
        assert!(matches!(store.load_outcome(ChunkPos::new(9, 9)), TerrainReadOutcome::CleanMiss));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_scan_reader_sees_rewrites_on_its_open_handle() {
        let dir = std::env::temp_dir().join(format!("mc_world_scan_rewrite_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let mut writer = RegionFile::open(&path, &dir, true).unwrap();
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(1, 0);
        writer.write_chunk(a, b"old a").unwrap();
        let initial_sector = writer.offsets[RegionFile::offset_index(a)];
        let mut reader = File::open(&path).unwrap();
        let mut scratch = ReadScratch::new();
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, a, &mut scratch).unwrap(), Some(b"old a".as_slice()));
        writer.write_chunk(a, b"rewritten a").unwrap();
        writer.write_chunk(b, b"new b").unwrap();
        assert_eq!(writer.offsets[RegionFile::offset_index(b)], initial_sector);
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, a, &mut scratch).unwrap(), Some(b"rewritten a".as_slice()));
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, b, &mut scratch).unwrap(), Some(b"new b".as_slice()));
        drop((writer, reader));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Region write → read → NBT → Chunk round-trip on a scratch file.
    #[test]
    fn region_write_read_roundtrip() {
        use mc_data::block::BlockState;
        use mc_data::math::BlockPos;
        let dir = std::env::temp_dir().join(format!("mc_world_test_region_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let _ = std::fs::remove_file(&path);
        let pos = ChunkPos { x: 3, z: -2 };
        let mut chunk = Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        chunk.set_block(BlockPos { x: 3, y: 60, z: -34 }, stone);
        chunk.set_block(BlockPos { x: 3, y: 61, z: -34 }, stone);
        let tag = crate::nbt_conv::chunk_to_nbt(&chunk);
        let mut payload = Vec::new();
        mc_nbt::write_named("", &tag, &mut payload).unwrap();
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        assert!(!rf.has_chunk(pos));
        rf.write_chunk(pos, &payload).unwrap();
        assert!(rf.has_chunk(pos));
        let mut scratch = ReadScratch::new();
        let back = rf.read_chunk(pos, &mut scratch).unwrap().expect("chunk present");
        let (_name, tag) = mc_nbt::read_named(back).unwrap();
        let chunk2 = crate::nbt_conv::chunk_from_nbt(&tag, crate::chunk::HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk parses");
        assert_eq!(chunk2.pos, pos);
        assert_eq!(chunk2.get_block(BlockPos { x: 3, y: 60, z: -34 }), stone);
        assert_eq!(chunk2.get_block(BlockPos { x: 3, y: 61, z: -34 }), stone);
        assert_eq!(chunk2.get_block(BlockPos { x: 4, y: 60, z: -34 }), BlockState::AIR);
        // Heightmaps survived (WORLD_SURFACE top is y=62 at that column).
        assert_eq!(chunk2.surface_first_available(3, 14), 62);
        rf.clear(pos).unwrap();
        assert!(!rf.has_chunk(pos));
        let _ = std::fs::remove_file(&path);
    }

    /// A region first opened for a load (`create = false`) must accept saves.
    #[test]
    fn region_opened_for_load_accepts_writes() {
        let dir = std::env::temp_dir().join(format!("mc_world_test_region_reopen_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let _ = std::fs::remove_file(&path);
        let pos = ChunkPos { x: 1, z: 1 };
        RegionFile::open(&path, &dir, true).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        rf.write_chunk(pos, &[10, 0, 0, 0]).unwrap();
        assert!(rf.has_chunk(pos));
        drop(rf);
        let _ = std::fs::remove_file(&path);
    }

    /// The `beichen-pregen` determinism gate (v2-plan Verification 5: "pregen
    /// is byte-identical twice", `--seed 20260930 --cells 12` into `det-a` and
    /// `det-b`). The wall clock is the one nondeterministic input in a region
    /// file: every save stamps its header slot with `getTimestamp()`
    /// (`RegionFile`). `set_fixed_timestamp` is what removes it,
    /// so the same chunks written twice through it must produce identical
    /// bytes, and the timestamp `None` default must NOT (proving the test can
    /// fail).
    #[test]
    fn fixed_timestamp_makes_writes_byte_identical() {
        let dir = std::env::temp_dir().join(format!(
            "mc_world_test_region_determinism_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // One chunk per region, at a position that makes the region key
        // exercise a mixed sign (`ChunkPos{x:3, z:-2}` is region `r.0.-1`).
        let chunks = [ChunkPos { x: 0, z: 0 }, ChunkPos { x: 3, z: -2 }, ChunkPos { x: 31, z: 31 }];
        let write = |name: &str, stamp: Option<i32>| -> Vec<(String, Vec<u8>)> {
            let sub = dir.join(name);
            // `ChunkStore::open` falls back to `<dir>/region` when no candidate
            // holds `.mca` files, so the directory has to exist for the save.
            std::fs::create_dir_all(sub.join("region")).unwrap();
            let mut store = ChunkStore::open(&sub, crate::chunk::HeightRange::OVERWORLD).unwrap();
            store.set_fixed_timestamp(stamp);
            for pos in chunks {
                let mut chunk = Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
                let stone = mc_data::block::BlockState::from_id(1).unwrap();
                chunk.set_block(mc_data::math::BlockPos { x: pos.x * 16, y: 60, z: pos.z * 16 }, stone);
                store.save(&mut chunk).unwrap();
            }
            store.flush().unwrap();
            drop(store);
            let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(sub.join("region"))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "mca"))
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (name, std::fs::read(e.path()).unwrap())
                })
                .collect();
            out.sort();
            out
        };

        let a = write("a", Some(0));
        let b = write("b", Some(0));
        assert_eq!(a.len(), 2, "three chunks over two regions");
        assert_eq!(
            a, b,
            "two runs with the same fixed timestamp must write identical region bytes"
        );

        // Negative control: the timestamp table is the only field that moves,
        // so a wall-clock run has to differ from the zero-stamped one (the
        // current epoch is never 0) and must differ in the first 8 KiB only —
        // the offset table plus the timestamp table, `RegionFile`.
        let c = write("c", None);
        for (name, bytes_a) in &a {
            let bytes_c = &c.iter().find(|(n, _)| n == name).expect("same region set").1;
            assert_ne!(
                bytes_c, bytes_a,
                "{name}: a wall-clock stamp must differ from the fixed one"
            );
            assert_eq!(
                bytes_a.len(),
                bytes_c.len(),
                "{name}: same chunks, so the same file size"
            );
            assert_eq!(
                &bytes_a[0..4096],
                &bytes_c[0..4096],
                "{name}: the chunk offset table never carries a timestamp"
            );
            assert_ne!(
                &bytes_a[4096..8192],
                &bytes_c[4096..8192],
                "{name}: the timestamp table is exactly what differs"
            );
            assert_eq!(
                &bytes_a[8192..],
                &bytes_c[8192..],
                "{name}: the chunk data sectors are unchanged"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Byte parity for the header patch: after a mixed sequence of saves
    /// and a clear, every byte of the on-disk 8 KiB header must equal the
    /// table serialization the old full-rewrite wrote, and the data
    /// sectors must round-trip (also through a fresh `RegionFile`, which
    /// re-parses only the header — proving the patched words are complete).
    #[test]
    fn patched_header_words_match_full_table() {
        let dir = std::env::temp_dir().join(format!("mc_world_header_patch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(5, 9);
        let c = ChunkPos::new(31, 31);
        let big = vec![0xABu8; 3 * SECTOR_BYTES]; // forces a sector move on rewrite
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.set_fixed_timestamp(Some(0x5EED));
        rf.write_chunk(a, b"chunk-a-v1").unwrap();
        rf.write_chunk(b, b"chunk-b").unwrap();
        rf.write_chunk(a, &big).unwrap(); // grows: a moves to fresh sectors
        rf.write_chunk(c, b"chunk-c").unwrap();
        rf.clear(b).unwrap();

        // Read the file as bytes and serialize the in-memory tables exactly
        // the way the old `write_header` did — they must be identical.
        let on_disk = std::fs::read(&path).unwrap();
        let mut expected_header = [0u8; HEADER_BYTES];
        for i in 0..SECTOR_INTS {
            expected_header[i * 4..i * 4 + 4].copy_from_slice(&rf.offsets[i].to_be_bytes());
            expected_header[SECTOR_BYTES + i * 4..SECTOR_BYTES + i * 4 + 4]
                .copy_from_slice(&rf.timestamps[i].to_be_bytes());
        }
        assert_eq!(
            &on_disk[..HEADER_BYTES],
            &expected_header[..],
            "patched header bytes must equal the full-table serialization"
        );
        // A fresh handle re-parses the header — every round-trip still works.
        drop(rf);
        let mut fresh = RegionFile::open(&path, &dir, false).unwrap();
        let mut scratch = ReadScratch::new();
        assert_eq!(fresh.read_chunk(a, &mut scratch).unwrap(), Some(big.as_slice()));
        assert_eq!(fresh.read_chunk(c, &mut scratch).unwrap(), Some(b"chunk-c".as_slice()));
        assert_eq!(fresh.read_chunk(b, &mut scratch).unwrap(), None, "cleared chunk");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `RegionFileStorage`'s LRU: opening past `CAP` closes the oldest
    /// handle, keeps the rest open, and an evicted region still reads and
    /// writes correctly on its next (re-opened) access.
    #[test]
    fn region_cache_evicts_lru_and_reopens() {
        let dir = std::env::temp_dir().join(format!("mc_world_region_lru_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = RegionCache::new(&dir);
        let pos_of = |x: i32, z: i32| ChunkPos::new(x * 32, z * 32);
        // CAP + 2 regions, each with one chunk; the first two handles
        // ((0,0) and (0,1)) are the eviction victims — recency is pure
        // insertion order here, no touches.
        for z in 0..RegionCache::CAP as i32 + 2 {
            let rf = cache.get_or_open((0, z), true).unwrap().unwrap();
            rf.write_chunk(pos_of(0, z), format!("chunk-{z}").as_bytes()).unwrap();
        }
        assert_eq!(cache.len(), RegionCache::CAP);
        assert!(!cache.files.contains_key(&(0, 0)), "oldest handle evicted");
        assert!(!cache.files.contains_key(&(0, 1)), "second oldest evicted");
        assert!(cache.files.contains_key(&(0, RegionCache::CAP as i32 + 1)));
        // The evicted regions' data is intact on disk and their handles
        // reopen on demand.
        let mut scratch = ReadScratch::new();
        for z in 0..2 {
            let rf = cache.get_or_open((0, z), false).unwrap().expect("reopen");
            assert_eq!(
                rf.read_chunk(pos_of(0, z), &mut scratch).unwrap(),
                Some(format!("chunk-{z}").as_bytes())
            );
        }
        // sync keeps everything open; close_all drains the map.
        cache.sync_all().unwrap();
        assert_eq!(cache.len(), RegionCache::CAP);
        cache.close_all();
        assert_eq!(cache.len(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A header read retries `Interrupted` and short reads, and an I/O error
    /// propagates: the old `unwrap_or(0)` read it as an empty file and zeroed
    /// every offset, so the next save overwrote the region header.
    #[test]
    fn header_read_retries_short_reads_and_propagates_errors() {
        struct Dribble {
            data: Vec<u8>,
            pos: usize,
            interrupt: bool,
        }
        impl Read for Dribble {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if std::mem::take(&mut self.interrupt) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let n = buf.len().min(3).min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        struct Eio;
        impl Read for Eio {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from_raw_os_error(5))
            }
        }
        let data: Vec<u8> = (0..HEADER_BYTES).map(|i| (i % 251) as u8).collect();
        let mut buf = [0u8; HEADER_BYTES];
        let mut full = Dribble { data: data.clone(), pos: 0, interrupt: true };
        assert_eq!(read_available(&mut full, &mut buf).unwrap(), HEADER_BYTES);
        assert_eq!(buf[..], data[..]);
        let mut short = Dribble { data: data[..100].to_vec(), pos: 0, interrupt: false };
        assert_eq!(read_available(&mut short, &mut buf).unwrap(), 100, "a genuinely short file reads short");
        assert!(read_available(&mut Eio, &mut buf).is_err(), "EIO is an error, not an empty file");
    }

    /// A block header with a negative length, or a length past its block
    /// size, is rejected before anything is allocated (an `i32::MAX` length
    /// used to become a ~4 GB decode attempt).
    #[test]
    fn lz4_rejects_negative_and_oversized_block_lengths() {
        let block = |token: u8, compressed: i32, original: i32| {
            let mut v = LZ4_MAGIC.to_vec();
            v.push(token);
            v.extend_from_slice(&compressed.to_le_bytes());
            v.extend_from_slice(&original.to_le_bytes());
            v.extend_from_slice(&0i32.to_le_bytes());
            v.extend_from_slice(&[0u8; 4]);
            v
        };
        // Level 6 names a 64 KiB block.
        let raw = LZ4_METHOD_RAW | 6;
        for stream in [
            block(raw, -1, -1),
            block(raw, 4, -4),
            block(raw, 4, i32::MAX),
            block(raw, 4, (1 << 16) + 1),
        ] {
            assert!(
                matches!(decompress_lz4_into(&stream, &mut Vec::new()), Err(AnvilError::Corrupt(_))),
                "rejected: {stream:?}"
            );
        }
    }

    fn replay_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("mc_world_replay_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn word_at(path: &Path, idx: usize) -> i32 {
        let bytes = std::fs::read(path).unwrap();
        i32::from_be_bytes(bytes[idx * 4..idx * 4 + 4].try_into().unwrap())
    }

    fn pwrite_file(path: &Path, offset: u64, bytes: &[u8]) {
        let mut f = OpenOptions::new().write(true).open(path).unwrap();
        f.seek(SeekFrom::Start(offset)).unwrap();
        f.write_all(bytes).unwrap();
    }

    /// Creation ordering: `open(create=true)` on a missing file publishes
    /// the full zeroed 8 KiB header (file + directory synced) before any
    /// chunk write, so a crash cannot leave a short torn header table.
    #[test]
    fn new_region_file_gets_full_header_before_any_write() {
        let dir = replay_dir("new_header");
        let path = dir.join("r.0.0.mca");
        let rf = RegionFile::open(&path, &dir, true).unwrap();
        assert_eq!(rf.file.metadata().unwrap().len(), HEADER_BYTES as u64);
        drop(rf);
        assert_eq!(std::fs::read(&path).unwrap(), vec![0u8; HEADER_BYTES]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `admit_checkpoint`: absent file is admitted with no side effects;
    /// a healthy slot passes; a corrupt framing fails closed without
    /// touching the disk.
    #[test]
    fn admit_checkpoint_absent_healthy_and_corrupt() {
        let dir = replay_dir("admit");
        let path = dir.join("r.0.0.mca");
        let pos = ChunkPos::new(0, 0);
        let mut cache = RegionCache::new(&dir);
        cache.admit_checkpoint(pos).unwrap();
        assert!(!path.exists(), "absent file must not be created");
        assert_eq!(cache.len(), 0, "absent file must not cache a handle");
        cache
            .get_or_open((0, 0), true)
            .unwrap()
            .unwrap()
            .write_chunk(pos, b"healthy")
            .unwrap();
        drop(cache);

        let mut cache = RegionCache::new(&dir);
        cache.admit_checkpoint(pos).unwrap();
        let healthy_word = word_at(&path, RegionFile::offset_index(pos));
        drop(cache);
        // Zero the framing length externally: a torn slot.
        pwrite_file(&path, (2 * SECTOR_BYTES) as u64, &0i32.to_be_bytes());
        let mut cache = RegionCache::new(&dir);
        assert!(
            matches!(cache.admit_checkpoint(pos), Err(AnvilError::MalformedHeader(_))),
            "torn framing must refuse checkpoint admission"
        );
        assert_eq!(word_at(&path, RegionFile::offset_index(pos)), healthy_word, "admission never writes");
        assert_eq!(i32::from_be_bytes(std::fs::read(&path).unwrap()[2 * SECTOR_BYTES..2 * SECTOR_BYTES + 4].try_into().unwrap()), 0);
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `prepare_replay` on a nonexistent file / absent slot (the entity
    /// tombstone shapes) is a no-op that creates nothing.
    #[test]
    fn prepare_replay_nonexistent_and_absent_slot_are_noops() {
        let dir = replay_dir("replay_absent");
        let path = dir.join("r.0.0.mca");
        let absent = ChunkPos::new(7, 7);
        let mut cache = RegionCache::new(&dir);
        cache.prepare_replay(absent).unwrap();
        assert!(!path.exists());
        assert_eq!(cache.len(), 0);
        let sibling = ChunkPos::new(1, 0);
        cache
            .get_or_open((0, 0), true)
            .unwrap()
            .unwrap()
            .write_chunk(sibling, b"sibling")
            .unwrap();
        drop(cache);
        let mut cache = RegionCache::new(&dir);
        cache.prepare_replay(absent).unwrap();
        let mut scratch = ReadScratch::new();
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        assert_eq!(rf.read_chunk(sibling, &mut scratch).unwrap(), Some(b"sibling".as_slice()));
        assert_eq!(rf.read_chunk(absent, &mut scratch).unwrap(), None);
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Invalid header word: normal paths stay fail-closed, but committed
    /// replay preparation clears only that slot — the healthy sibling's
    /// word and payload are byte-identical afterwards.
    #[test]
    fn prepare_replay_clears_invalid_word_only_for_target() {
        let dir = replay_dir("replay_invalid_word");
        let path = dir.join("r.0.0.mca");
        let sibling = ChunkPos::new(1, 0);
        let target = ChunkPos::new(0, 0);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(sibling, b"sibling-payload").unwrap();
        rf.write_chunk(target, b"target-payload").unwrap();
        rf.close().unwrap();
        let sibling_word = word_at(&path, RegionFile::offset_index(sibling));
        // Out-of-bounds sector claim in the target slot only.
        pwrite_file(
            &path,
            (RegionFile::offset_index(target) * 4) as u64,
            &((9u32 << 8) | 1).to_be_bytes(),
        );

        let mut cache = RegionCache::new(&dir);
        let mut scratch = ReadScratch::new();
        {
            let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
            assert!(matches!(rf.write_chunk(target, b"blind"), Err(AnvilError::MalformedHeader(_))));
            assert!(matches!(rf.read_chunk(target, &mut scratch), Err(AnvilError::MalformedHeader(_))));
            assert_eq!(rf.read_chunk(sibling, &mut scratch).unwrap(), Some(b"sibling-payload".as_slice()));
        }
        cache.prepare_replay(target).unwrap();
        assert_eq!(word_at(&path, RegionFile::offset_index(target)), 0, "only the target word is cleared");
        assert_eq!(word_at(&path, RegionFile::offset_index(sibling)), sibling_word);
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        assert!(!rf.malformed_slot(target));
        rf.write_chunk(target, b"replayed").unwrap();
        assert_eq!(rf.read_chunk(target, &mut scratch).unwrap(), Some(b"replayed".as_slice()));
        assert_eq!(rf.read_chunk(sibling, &mut scratch).unwrap(), Some(b"sibling-payload".as_slice()));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Torn data sectors: a ZERO framing sector and an EOF-truncated data
    /// sector are both cleared for their redo targets only.
    #[test]
    fn prepare_replay_clears_zero_and_eof_data_sectors() {
        let dir = replay_dir("replay_torn_sector");
        let path = dir.join("r.0.0.mca");
        let sibling = ChunkPos::new(2, 0); // sector 2
        let zero_target = ChunkPos::new(0, 0); // sector 3
        let eof_target = ChunkPos::new(1, 0); // sector 4 (last)
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(sibling, b"sibling-payload").unwrap();
        rf.write_chunk(zero_target, b"zero-target").unwrap();
        rf.write_chunk(eof_target, b"eof-target").unwrap();
        rf.close().unwrap();
        let sibling_word = word_at(&path, RegionFile::offset_index(sibling));
        // ZERO framing length at sector 3; EOF inside sector 4's payload
        // (past its 5-byte frame, so the header word itself still parses).
        pwrite_file(&path, (3 * SECTOR_BYTES) as u64, &0i32.to_be_bytes());
        {
            let f = OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len((4 * SECTOR_BYTES + 10) as u64).unwrap();
        }

        let mut cache = RegionCache::new(&dir);
        let mut scratch = ReadScratch::new();
        {
            let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
            assert!(
                matches!(rf.write_chunk(zero_target, b"blind"), Err(AnvilError::MalformedHeader(_))),
                "normal quarantine stays fail-closed before replay preparation"
            );
        }
        cache.prepare_replay(zero_target).unwrap();
        cache.prepare_replay(eof_target).unwrap();
        assert_eq!(word_at(&path, RegionFile::offset_index(sibling)), sibling_word);
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        rf.write_chunk(zero_target, b"zero-replayed").unwrap();
        rf.write_chunk(eof_target, b"eof-replayed").unwrap();
        assert_eq!(rf.read_chunk(zero_target, &mut scratch).unwrap(), Some(b"zero-replayed".as_slice()));
        assert_eq!(rf.read_chunk(eof_target, &mut scratch).unwrap(), Some(b"eof-replayed".as_slice()));
        assert_eq!(rf.read_chunk(sibling, &mut scratch).unwrap(), Some(b"sibling-payload".as_slice()));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Short (torn) header: the file is zero-extended preserving the
    /// surviving prefix words; only the redo target's word is cleared and
    /// the sibling word stays exactly as found (fail-closed, not zeroed).
    #[test]
    fn prepare_replay_recovers_short_header_preserving_prefix() {
        let dir = replay_dir("replay_short_header");
        let path = dir.join("r.0.0.mca");
        let target = ChunkPos::new(0, 0);
        let sibling = ChunkPos::new(1, 0);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(target, b"target-payload").unwrap();
        rf.write_chunk(sibling, b"sibling-payload").unwrap();
        rf.close().unwrap();
        let sibling_word = word_at(&path, RegionFile::offset_index(sibling));
        {
            let f = OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len(100).unwrap();
        }

        let mut cache = RegionCache::new(&dir);
        cache.prepare_replay(target).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), HEADER_BYTES as u64);
        assert_eq!(word_at(&path, RegionFile::offset_index(target)), 0);
        assert_eq!(
            word_at(&path, RegionFile::offset_index(sibling)),
            sibling_word,
            "unrelated prefix words are preserved, not blindly zeroed"
        );
        let mut scratch = ReadScratch::new();
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        assert!(rf.malformed_slot(sibling), "non-target torn slot stays quarantined");
        assert!(matches!(rf.write_chunk(sibling, b"blind"), Err(AnvilError::MalformedHeader(_))));
        rf.write_chunk(target, b"replayed").unwrap();
        assert_eq!(rf.read_chunk(target, &mut scratch).unwrap(), Some(b"replayed".as_slice()));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A healthy slot needs no preparation: replay prep must not clear or
    /// otherwise disturb it (the normal write replaces it).
    #[test]
    fn prepare_replay_healthy_slot_is_noop() {
        let dir = replay_dir("replay_healthy");
        let path = dir.join("r.0.0.mca");
        let target = ChunkPos::new(0, 0);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(target, b"healthy").unwrap();
        rf.close().unwrap();
        let word = word_at(&path, RegionFile::offset_index(target));
        let mut cache = RegionCache::new(&dir);
        cache.prepare_replay(target).unwrap();
        assert_eq!(word_at(&path, RegionFile::offset_index(target)), word);
        let mut scratch = ReadScratch::new();
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        assert_eq!(rf.read_chunk(target, &mut scratch).unwrap(), Some(b"healthy".as_slice()));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// External `.mcc`: oversized payloads publish via temp+sync+rename,
    /// round-trip through the stub, survive overwrite, and `clear`
    /// removes the stream durably (no temp file left behind).
    #[test]
    fn external_mcc_roundtrip_overwrite_and_clear() {
        let dir = replay_dir("external_mcc");
        let path = dir.join("r.0.0.mca");
        let pos = ChunkPos::new(0, 0);
        let mcc = dir.join(format!("c.{}.{}.mcc", pos.x, pos.z));
        // The external threshold applies after compression. Use a
        // deterministic high-entropy stream, not a repeating byte pattern.
        let payload = |mut seed: u32| -> Vec<u8> {
            let mut bytes = vec![0; 1_200_000];
            for word in bytes.chunks_exact_mut(4) {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                word.copy_from_slice(&seed.to_le_bytes());
            }
            bytes
        };
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        let first = payload(0x1020_3040);
        rf.write_chunk(pos, &first).unwrap();
        assert!(mcc.exists(), "oversized chunk must publish a .mcc stream");
        assert!(!dir.join("tmp-0.0.mcc").exists(), "temp stream must be renamed away");
        let mut scratch = ReadScratch::new();
        assert_eq!(rf.read_chunk(pos, &mut scratch).unwrap(), Some(first.as_slice()));
        let second = payload(0x99aa_bbcc);
        rf.write_chunk(pos, &second).unwrap();
        assert_eq!(rf.read_chunk(pos, &mut scratch).unwrap(), Some(second.as_slice()));
        rf.clear(pos).unwrap();
        assert!(!mcc.exists(), "clear must remove the external stream");
        assert!(!rf.has_chunk(pos));
        assert_eq!(rf.read_chunk(pos, &mut scratch).unwrap(), None);
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn read_payload(rf: &mut RegionFile, pos: ChunkPos) -> Option<Vec<u8>> {
        let mut scratch = ReadScratch::new();
        rf.read_chunk(pos, &mut scratch).unwrap().map(|b| b.to_vec())
    }

    fn assert_simulated_fault(err: &AnvilError, message: &str) {
        assert!(
            matches!(err, AnvilError::Io(e) if e.to_string().contains(message)),
            "expected simulated fault {message:?}, got {err:?}"
        );
    }

    fn fault_payload(seed: u32) -> Vec<u8> {
        let mut bytes = vec![0; 1_200_000];
        let mut seed = seed;
        for word in bytes.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            word.copy_from_slice(&seed.to_le_bytes());
        }
        bytes
    }

    /// Single write: data-write and header-write failures (including a
    /// timestamp-word failure after the offset word landed) free the new
    /// allocation, keep the in-memory and on-disk header at the old chunk,
    /// and leave the old payload readable — through the same handle and
    /// after reopen. A later successful batch (full-header flush) must
    /// not publish the failed slot's speculative offset.
    #[test]
    fn failed_single_write_keeps_old_payload_at_data_and_header_faults() {
        let dir = replay_dir("fault_single");
        let path = dir.join("r.0.0.mca");
        let (a, b, c) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0), ChunkPos::new(2, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap();
        rf.write_chunk(b, b"old-b").unwrap();
        rf.write_chunk(c, b"old-c").unwrap();
        let (idx_a, word_a, stamp_a) = (
            RegionFile::offset_index(a),
            rf.offsets[RegionFile::offset_index(a)],
            rf.timestamps[RegionFile::offset_index(a)],
        );
        assert_eq!(get_sector_number(word_a), 2);

        // (point, skip, message): data write; offset word; timestamp word
        // after the offset word landed.
        for (point, skip, message) in [
            (WriteFaultPoint::Data, 0, "simulated ENOSPC data write"),
            (WriteFaultPoint::Header, 0, "simulated EIO offset write"),
            (WriteFaultPoint::Header, 1, "simulated EIO timestamp write"),
        ] {
            rf.set_write_fault_for_test(point, skip, message);
            let err = rf.write_chunk(a, b"new-a").unwrap_err();
            assert_simulated_fault(&err, message);
            assert_eq!(rf.offsets[idx_a], word_a, "in-memory offset must not speculate");
            assert_eq!(rf.timestamps[idx_a], stamp_a, "in-memory timestamp must not speculate");
            assert!(!rf.used.get(5), "failed allocation at sector 5 must be freed");
            assert!(rf.used.get(2) && rf.used.get(3) && rf.used.get(4), "old sectors stay allocated");
            assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        }
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(rf.offsets[idx_a], word_a, "on-disk offset restored after partial header patch");
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));

        // Poison check: a successful batch flushes the full header table;
        // the failed slot must still publish its old offset.
        let (b_new, c_new) = (compress_zlib(b"new-b"), compress_zlib(b"new-c"));
        rf.write_compressed_batch(&[(b, &b_new), (c, &c_new)]).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"new-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"new-c"[..]));

        rf.write_chunk(a, b"new-a").unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Batch data-write failure: no planned allocation leaks, no in-memory
    /// offset speculates, every pre-batch payload (targets and the healthy
    /// sibling) stays readable, and a later successful batch does not
    /// flush the failed entries. Retry then succeeds after reopen.
    #[test]
    fn failed_batch_data_write_keeps_old_payloads_and_never_flushes_speculative_offsets() {
        let dir = replay_dir("fault_batch_data");
        let path = dir.join("r.0.0.mca");
        let (a, b, c, d) = (
            ChunkPos::new(0, 0),
            ChunkPos::new(1, 0),
            ChunkPos::new(2, 0),
            ChunkPos::new(3, 0),
        );
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap();
        rf.write_chunk(b, b"old-b").unwrap();
        rf.write_chunk(c, b"old-c").unwrap();
        let words: Vec<i32> = [a, b, c].iter().map(|p| rf.offsets[RegionFile::offset_index(*p)]).collect();

        let (a_new, b_new) = (compress_zlib(b"new-a"), compress_zlib(b"new-b"));
        rf.set_write_fault_for_test(WriteFaultPoint::Data, 0, "simulated ENOSPC batch data");
        let err = rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap_err();
        assert_simulated_fault(&err, "simulated ENOSPC batch data");
        for (pos, word) in [a, b, c].iter().zip(&words) {
            assert_eq!(rf.offsets[RegionFile::offset_index(*pos)], *word);
        }
        assert!(!rf.used.get(5) && !rf.used.get(6), "planned sectors 5-6 must be freed");
        assert!(rf.used.get(2) && rf.used.get(3) && rf.used.get(4), "old sectors stay allocated");
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"old-c"[..]));

        let (c_new, d_new) = (compress_zlib(b"new-c"), compress_zlib(b"new-d"));
        rf.write_compressed_batch(&[(c, &c_new), (d, &d_new)]).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]), "no speculative flush of a");
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]), "no speculative flush of b");
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"new-c"[..]));
        assert_eq!(read_payload(&mut rf, d).as_deref(), Some(&b"new-d"[..]));

        rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"new-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"new-c"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Batch header-write failure after every data run landed: allocations
    /// freed, old header restored on disk, old payloads readable after
    /// reopen, and the retry succeeds.
    #[test]
    fn failed_batch_header_write_keeps_old_payloads_and_frees_allocations() {
        let dir = replay_dir("fault_batch_header");
        let path = dir.join("r.0.0.mca");
        let (a, b, c) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0), ChunkPos::new(2, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap();
        rf.write_chunk(b, b"old-b").unwrap();
        rf.write_chunk(c, b"old-c").unwrap();
        let words: Vec<i32> = [a, b].iter().map(|p| rf.offsets[RegionFile::offset_index(*p)]).collect();

        let (a_new, b_new) = (compress_zlib(b"new-a"), compress_zlib(b"new-b"));
        rf.set_write_fault_for_test(WriteFaultPoint::Header, 0, "simulated EIO batch header");
        let err = rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO batch header");
        for (pos, word) in [a, b].iter().zip(&words) {
            assert_eq!(rf.offsets[RegionFile::offset_index(*pos)], *word);
        }
        assert!(!rf.used.get(5) && !rf.used.get(6), "planned sectors 5-6 must be freed");
        assert!(rf.used.get(2) && rf.used.get(3) && rf.used.get(4), "old sectors stay allocated");
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));
        drop(rf);

        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]), "old header restored on disk");
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"old-c"[..]));
        rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"new-b"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// External (`.mcc`) single write: a failure at staging, stub write,
    /// publication, or header patch leaves the old stream byte-identical —
    /// same handle and after reopen — with no temp/backup leftovers and
    /// no leaked stub sector. The clean retry then publishes the new
    /// stream.
    #[test]
    fn failed_external_write_keeps_old_mcc_at_every_stage() {
        let dir = replay_dir("fault_external");
        let path = dir.join("r.0.0.mca");
        let (pos, sibling) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let old_ext = fault_payload(0x1020_3040);
        let new_ext = fault_payload(0x99aa_bbcc);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(pos, &old_ext).unwrap();
        rf.write_chunk(sibling, b"sibling").unwrap();
        let idx = RegionFile::offset_index(pos);
        let word = rf.offsets[idx];
        assert_eq!(get_sector_number(word), 2);
        assert!(dir.join("c.0.0.mcc").exists());

        for (point, message) in [
            (WriteFaultPoint::External, "simulated ENOSPC external staging"),
            (WriteFaultPoint::Data, "simulated EIO stub write"),
            (WriteFaultPoint::ExternalPublish, "simulated ENOSPC external publish"),
            (WriteFaultPoint::Header, "simulated EIO header patch"),
        ] {
            rf.set_write_fault_for_test(point, 0, message);
            let err = rf.write_chunk(pos, &new_ext).unwrap_err();
            assert_simulated_fault(&err, message);
            assert_eq!(rf.offsets[idx], word, "external failure must not speculate the stub offset");
            assert!(!rf.used.get(4), "failed stub sector 4 must be freed");
            assert_eq!(read_payload(&mut rf, pos).as_deref(), Some(old_ext.as_slice()));
            assert_eq!(read_payload(&mut rf, sibling).as_deref(), Some(&b"sibling"[..]));
            let leftovers: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("tmp-"))
                .collect();
            assert!(leftovers.is_empty(), "stage leftovers after {message}: {leftovers:?}");
        }
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, pos).as_deref(), Some(old_ext.as_slice()));

        rf.write_chunk(pos, &new_ext).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, pos).as_deref(), Some(new_ext.as_slice()));
        assert_eq!(read_payload(&mut rf, sibling).as_deref(), Some(&b"sibling"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Batch with an external entry: a header failure after the external
    /// stream was published rolls the `.mcc` back to the old stream (from
    /// its backup) and the internal sibling back to its old payload; the
    /// retry then commits both.
    #[test]
    fn failed_batch_with_external_keeps_old_payloads() {
        let dir = replay_dir("fault_batch_external");
        let path = dir.join("r.0.0.mca");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let old_ext = fault_payload(0x1357_9bdf);
        let new_ext = fault_payload(0x2468_ace0);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap();
        rf.write_chunk(b, &old_ext).unwrap();
        let (a_new, b_new) = (compress_zlib(b"new-a"), compress_zlib(&new_ext));

        rf.set_write_fault_for_test(WriteFaultPoint::Header, 0, "simulated EIO batch header");
        let err = rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO batch header");
        assert!(!rf.used.get(4) && !rf.used.get(5), "planned sectors 4-5 must be freed");
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(old_ext.as_slice()));
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(old_ext.as_slice()));

        rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap();
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(new_ext.as_slice()));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Batch duplicates (internal): only the last entry for a repeated
    /// `ChunkPos` is planned — the superseded multi-sector entry allocates
    /// nothing (no sector leak), the last payload reads back, and the
    /// freed old sectors are the first-fit reuse targets afterwards.
    #[test]
    fn batch_duplicate_internal_last_write_wins_without_sector_leak() {
        let dir = replay_dir("batch_dup_internal");
        let path = dir.join("r.0.0.mca");
        let (a, b, c) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0), ChunkPos::new(2, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap(); // sector 2
        rf.write_chunk(b, b"old-b").unwrap(); // sector 3

        let a_first = compress_zlib(&vec![b'A'; 9000]); // superseded (~3 sectors)
        let a_last = compress_zlib(b"a-last");
        let b_new = compress_zlib(b"b-new");
        rf.write_compressed_batch(&[(a, &a_first), (b, &b_new), (a, &a_last)]).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"a-last"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"b-new"[..]));
        // Kept entries allocated b@4 then a@5; old sectors 2-3 freed, and
        // nothing at or past 6 was ever taken by the superseded entry.
        assert!(rf.used.get(4) && rf.used.get(5), "planned sectors retained");
        assert!(!rf.used.get(2) && !rf.used.get(3), "old sectors freed exactly once");
        assert!((6..24).all(|s| !rf.used.get(s)), "superseded entry leaked no sector");

        rf.write_chunk(c, b"c").unwrap();
        assert_eq!(get_sector_number(rf.offsets[RegionFile::offset_index(c)]), 2, "first-fit reuses freed sector 2");
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"a-last"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"b-new"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"c"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Batch duplicates across the internal/external boundary: an
    /// external entry superseded by an internal last write stages no
    /// `.mcc` at all; two external entries for one position stage/publish
    /// exactly once (no temp collision, no leaked stub), and the last
    /// stream reads back.
    #[test]
    fn batch_duplicate_external_last_write_wins_without_temp_collision() {
        let dir = replay_dir("batch_dup_external");
        let path = dir.join("r.0.0.mca");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mcc = dir.join("c.0.0.mcc");
        let old_ext = fault_payload(0x1020_3040);
        let ext_v1 = fault_payload(0x99aa_bbcc);
        let ext_v2 = fault_payload(0x55dd_3311);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, &old_ext).unwrap(); // stub sector 2 + .mcc
        rf.write_chunk(b, b"old-b").unwrap(); // sector 3
        let tmp_leftovers = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("tmp-"))
                .collect()
        };

        // External superseded by internal: the external payload is never
        // staged (no temp/backup churn for this position).
        let (ext_v1_c, small_c) = (compress_zlib(&ext_v1), compress_zlib(b"a-small"));
        rf.write_compressed_batch(&[(a, &ext_v1_c), (a, &small_c)]).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"a-small"[..]));
        assert!(tmp_leftovers(&dir).is_empty(), "superseded external left temp files");

        // Internal + external + external for one position in a single
        // batch: only the last (external v2) is planned.
        let (mid_c, b_new_c, ext_v2_c) =
            (compress_zlib(b"a-mid"), compress_zlib(b"b-new"), compress_zlib(&ext_v2));
        rf.write_compressed_batch(&[(a, &mid_c), (a, &ext_v1_c), (b, &b_new_c), (a, &ext_v2_c)]).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(ext_v2.as_slice()));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"b-new"[..]));
        assert!(mcc.exists());
        assert!(tmp_leftovers(&dir).is_empty(), "duplicate external left temp/backup files");
        // b_new took the freed sector 2, the v2 stub took sector 5; the
        // superseded mid/external entries allocated nothing.
        assert!(rf.used.get(2) && rf.used.get(5), "kept entries' sectors");
        assert!(!rf.used.get(3) && !rf.used.get(4), "old sectors freed exactly once");
        assert!((6..24).all(|s| !rf.used.get(s)), "superseded entries leaked no sector");
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(ext_v2.as_slice()));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"b-new"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Double failure (batch): the header write fails *and* the old-header
    /// restore fails. The combined error is returned, planned slots are
    /// quarantined (`rollback_failed` — no served uncommitted payload, no
    /// sector reuse, healthy sibling unaffected), a plain retry refuses,
    /// and committed-redo replay (`prepare_replay_slot` + rewrite)
    /// recovers the slots on the same handle.
    #[test]
    fn failed_batch_header_and_restore_quarantines_slots_until_redo_replay() {
        let dir = replay_dir("fault_batch_header_double");
        let path = dir.join("r.0.0.mca");
        let (a, b, c) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0), ChunkPos::new(2, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap(); // sector 2
        rf.write_chunk(b, b"old-b").unwrap(); // sector 3
        rf.write_chunk(c, b"old-c").unwrap(); // sector 4
        let words: Vec<i32> = [a, b].iter().map(|p| rf.offsets[RegionFile::offset_index(*p)]).collect();

        let (a_new, b_new) = (compress_zlib(b"new-a"), compress_zlib(b"new-b"));
        rf.set_write_fault_times_for_test(WriteFaultPoint::Header, 0, 2, "simulated EIO batch header");
        let err = rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO batch header");
        assert!(err.to_string().contains("rollback failed"), "rollback error not dropped: {err}");
        for (pos, word) in [a, b].iter().zip(&words) {
            assert_eq!(rf.offsets[RegionFile::offset_index(*pos)], *word, "in-memory offset must not speculate");
        }
        assert!(rf.rollback_failed[RegionFile::offset_index(a)]);
        assert!(rf.rollback_failed[RegionFile::offset_index(b)]);
        assert!(!rf.rollback_failed[RegionFile::offset_index(c)], "healthy sibling stays usable");
        assert!(rf.used.get(5) && rf.used.get(6), "possibly disk-referenced planned sectors retained");
        assert!(rf.used.get(2) && rf.used.get(3) && rf.used.get(4), "old sectors stay allocated");

        let mut scratch = ReadScratch::new();
        let err = rf.read_chunk(a, &mut scratch).unwrap_err();
        assert!(
            matches!(err, AnvilError::Io(_)) && err.to_string().contains("failed rollback"),
            "quarantined slot must not serve: {err:?}"
        );
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"old-c"[..]));

        // Plain retry refuses before allocating anything.
        let err = rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap_err();
        assert!(matches!(err, AnvilError::Io(_)) && err.to_string().contains("failed rollback"), "got {err:?}");
        assert!(rf.used.get(5) && rf.used.get(6), "retry must not reuse retained sectors");

        // Committed-redo recovery on the same handle.
        rf.prepare_replay_slot(a).unwrap();
        rf.prepare_replay_slot(b).unwrap();
        assert!(!rf.rollback_failed[RegionFile::offset_index(a)]);
        assert!(!rf.rollback_failed[RegionFile::offset_index(b)]);
        assert_eq!(read_payload(&mut rf, a), None);
        assert_eq!(read_payload(&mut rf, b), None);
        rf.write_compressed_batch(&[(a, &a_new), (b, &b_new)]).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"new-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"old-c"[..]));
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"new-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"new-b"[..]));
        assert_eq!(read_payload(&mut rf, c).as_deref(), Some(&b"old-c"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Double failure (single, header restore): the offset-word patch
    /// fails and restoring the old words fails too. Same quarantine
    /// contract as the batch case; redo replay then rewrites the slot.
    #[test]
    fn failed_single_header_restore_quarantines_slot_until_redo_replay() {
        let dir = replay_dir("fault_single_header_double");
        let path = dir.join("r.0.0.mca");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap(); // sector 2
        rf.write_chunk(b, b"old-b").unwrap(); // sector 3
        let idx_a = RegionFile::offset_index(a);
        let word_a = rf.offsets[idx_a];

        rf.set_write_fault_times_for_test(WriteFaultPoint::Header, 0, 2, "simulated EIO header restore");
        let err = rf.write_chunk(a, b"new-a").unwrap_err();
        assert_simulated_fault(&err, "simulated EIO header restore");
        assert!(err.to_string().contains("rollback failed"), "rollback error not dropped: {err}");
        assert!(rf.rollback_failed[idx_a]);
        assert!(!rf.rollback_failed[RegionFile::offset_index(b)]);
        assert_eq!(rf.offsets[idx_a], word_a, "in-memory offset must not speculate");
        assert!(rf.used.get(4), "new sector retained: disk slot may reference it");
        assert!(rf.used.get(2) && rf.used.get(3), "old sectors stay allocated");
        let mut scratch = ReadScratch::new();
        assert!(rf.read_chunk(a, &mut scratch).is_err(), "quarantined slot must not serve");
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));

        let err = rf.write_chunk(a, b"new-a").unwrap_err();
        assert!(matches!(err, AnvilError::Io(_)) && err.to_string().contains("failed rollback"), "got {err:?}");
        assert!(rf.used.get(4), "retry must not reuse the retained sector");

        rf.prepare_replay_slot(a).unwrap();
        assert!(!rf.rollback_failed[idx_a]);
        assert_eq!(read_payload(&mut rf, a), None);
        rf.write_chunk(a, b"redo-a").unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"redo-a"[..]));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"redo-a"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Double failure (published external rollback): the header patch
    /// fails after the new `.mcc` was published, and restoring the backup
    /// over the target fails too. The slot is quarantined, the retained
    /// stub sector is not freed, and the last backup survives a normal
    /// retry untouched (retry refuses before staging). Committed-redo
    /// replay clears the slot (dropping the uncommitted target) and the
    /// redo write then publishes cleanly with no temp leftovers.
    #[test]
    fn failed_published_external_rollback_preserves_backup_until_redo_replay() {
        let dir = replay_dir("fault_external_rollback_double");
        let path = dir.join("r.0.0.mca");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let old_ext = fault_payload(0x1357_9bdf);
        let new_ext = fault_payload(0x2468_ace0);
        let redo_ext = fault_payload(0x7777_1111);
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, &old_ext).unwrap(); // stub sector 2 + .mcc
        rf.write_chunk(b, b"sibling").unwrap(); // sector 3
        let idx_a = RegionFile::offset_index(a);
        let word_a = rf.offsets[idx_a];
        let mcc = dir.join("c.0.0.mcc");
        let backup = dir.join("tmp-backup-0.0.mcc");
        assert!(mcc.exists() && !backup.exists());

        rf.set_write_fault_for_test(WriteFaultPoint::Header, 0, "simulated EIO header patch");
        rf.set_write_fault_for_test(WriteFaultPoint::ExternalRollback, 0, "simulated EIO external rollback");
        let err = rf.write_chunk(a, &new_ext).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO header patch");
        assert!(err.to_string().contains("rollback failed"), "rollback error not dropped: {err}");
        assert!(rf.rollback_failed[idx_a], "published-rollback failure quarantines the slot");
        assert_eq!(rf.offsets[idx_a], word_a, "in-memory offset must not speculate");
        assert!(rf.used.get(4), "new stub sector retained, not freed for reuse");
        assert!(backup.exists(), "last backup preserved after failed rollback");
        assert!(mcc.exists(), "uncommitted stream still at target until redo replay");
        let mut scratch = ReadScratch::new();
        let err = rf.read_chunk(a, &mut scratch).unwrap_err();
        assert!(
            matches!(err, AnvilError::Io(_)) && err.to_string().contains("failed rollback"),
            "quarantined slot must not serve the uncommitted stream: {err:?}"
        );
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"sibling"[..]));

        // Normal retry refuses before staging, so it cannot delete the
        // last backup (stage_external would remove the backup name).
        let err = rf.write_chunk(a, &new_ext).unwrap_err();
        assert!(matches!(err, AnvilError::Io(_)) && err.to_string().contains("failed rollback"), "got {err:?}");
        assert!(backup.exists(), "retry must not delete the last backup");
        assert!(rf.used.get(4), "retry must not reuse the retained stub sector");

        // Committed-redo recovery: prepare clears the slot and drops the
        // uncommitted target; the redo write stages fresh (the orphaned
        // backup name is only removed now, with no slot referencing it).
        rf.prepare_replay_slot(a).unwrap();
        assert!(!rf.rollback_failed[idx_a]);
        assert_eq!(rf.offsets[idx_a], 0);
        assert!(!mcc.exists(), "redo preparation drops the uncommitted target stream");
        rf.write_chunk(a, &redo_ext).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(redo_ext.as_slice()));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"sibling"[..]));
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "redo write left temp/backup files: {leftovers:?}");
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(redo_ext.as_slice()));
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"sibling"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `clear`: a header failure after the offset word landed restores the
    /// old words — the chunk stays readable (same handle and reopened) and
    /// the retry clears it.
    #[test]
    fn failed_clear_header_fault_keeps_chunk_readable() {
        let dir = replay_dir("fault_clear");
        let path = dir.join("r.0.0.mca");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(a, b"old-a").unwrap();
        rf.write_chunk(b, b"old-b").unwrap();
        let (idx_a, word_a) = (RegionFile::offset_index(a), rf.offsets[RegionFile::offset_index(a)]);

        rf.set_write_fault_for_test(WriteFaultPoint::Header, 1, "simulated EIO clear timestamp");
        let err = rf.clear(a).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO clear timestamp");
        assert_eq!(rf.offsets[idx_a], word_a);
        assert!(rf.used.get(get_sector_number(word_a)), "failed clear must not free the sector");
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a).as_deref(), Some(&b"old-a"[..]));

        rf.clear(a).unwrap();
        assert_eq!(read_payload(&mut rf, a), None);
        assert_eq!(read_payload(&mut rf, b).as_deref(), Some(&b"old-b"[..]));
        drop(rf);
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(read_payload(&mut rf, a), None);
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Replay preparation shares the header-patch path: a failure there
    /// restores the torn slot's word byte-identical, and the retry clears
    /// only that slot.
    #[test]
    fn failed_prepare_replay_header_fault_restores_torn_word() {
        let dir = replay_dir("fault_replay_clear");
        let path = dir.join("r.0.0.mca");
        let (target, sibling) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(sibling, b"sibling-payload").unwrap();
        rf.write_chunk(target, b"target-payload").unwrap();
        rf.close().unwrap();
        let sibling_word = word_at(&path, RegionFile::offset_index(sibling));
        let bad_word = ((9u32 << 8) | 1) as i32;
        pwrite_file(&path, (RegionFile::offset_index(target) * 4) as u64, &bad_word.to_be_bytes());

        let mut cache = RegionCache::new(&dir);
        {
            let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
            rf.set_write_fault_for_test(WriteFaultPoint::Header, 1, "simulated EIO replay clear");
        }
        let err = cache.prepare_replay(target).unwrap_err();
        assert_simulated_fault(&err, "simulated EIO replay clear");
        assert_eq!(word_at(&path, RegionFile::offset_index(target)), bad_word, "torn word restored");
        assert_eq!(word_at(&path, RegionFile::offset_index(sibling)), sibling_word);

        cache.prepare_replay(target).unwrap();
        assert_eq!(word_at(&path, RegionFile::offset_index(target)), 0);
        assert_eq!(word_at(&path, RegionFile::offset_index(sibling)), sibling_word);
        let mut rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        rf.write_chunk(target, b"replayed").unwrap();
        assert_eq!(read_payload(&mut rf, target).as_deref(), Some(&b"replayed"[..]));
        assert_eq!(read_payload(&mut rf, sibling).as_deref(), Some(&b"sibling-payload"[..]));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `admit_write` must check the claimed frame against the real EOF:
    /// a length that fits the allocated sectors but runs past the end of
    /// the file is malformed — the write is refused and every on-disk
    /// byte (including the healthy sibling's) is untouched.
    #[test]
    fn admit_write_refuses_frame_past_real_eof() {
        let dir = replay_dir("admit_eof");
        let path = dir.join("r.0.0.mca");
        let (sibling, target) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(sibling, b"sibling").unwrap();
        rf.write_chunk(target, b"framed").unwrap();
        rf.close().unwrap();
        // Target sits in sector 3. Claim a 4000-byte frame (fits its one
        // allocated sector) but truncate the file inside that frame.
        pwrite_file(&path, (3 * SECTOR_BYTES) as u64, &4000i32.to_be_bytes());
        {
            let f = OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len((3 * SECTOR_BYTES + 100) as u64).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let target_word = word_at(&path, RegionFile::offset_index(target));

        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert!(!rf.malformed_slot(target), "open only defers the frame check to admit time");
        assert!(matches!(rf.write_chunk(target, b"overwrite"), Err(AnvilError::MalformedHeader(_))));
        assert!(rf.malformed_slot(target), "frame past EOF is malformed once admitted");
        assert_eq!(rf.offsets[RegionFile::offset_index(target)], target_word);
        assert_eq!(std::fs::read(&path).unwrap(), before, "refused write left every byte untouched");
        assert_eq!(read_payload(&mut rf, sibling).as_deref(), Some(&b"sibling"[..]));
        drop(rf);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `invalidate` drops the cached handle (next access re-reads the
    /// file from disk) and is a no-op for absent handles/files.
    #[test]
    fn invalidate_drops_stale_handle_and_reopens() {
        let dir = replay_dir("invalidate");
        let path = dir.join("r.0.0.mca");
        let target = ChunkPos::new(0, 0);
        let sibling = ChunkPos::new(1, 0);
        let mut cache = RegionCache::new(&dir);
        cache.invalidate(ChunkPos::new(32, 0)).unwrap();
        assert_eq!(cache.len(), 0);
        assert!(!dir.join("r.1.0.mca").exists());
        {
            let rf = cache.get_or_open((0, 0), true).unwrap().unwrap();
            rf.write_chunk(target, b"target").unwrap();
            rf.write_chunk(sibling, b"sibling").unwrap();
        }
        // External corruption of the sibling word while the handle is cached.
        pwrite_file(
            &path,
            (RegionFile::offset_index(sibling) * 4) as u64,
            &((9u32 << 8) | 1).to_be_bytes(),
        );
        cache.invalidate(target).unwrap();
        assert_eq!(cache.len(), 0);
        cache.invalidate(target).unwrap();
        let mut scratch = ReadScratch::new();
        let rf = cache.get_or_open((0, 0), false).unwrap().unwrap();
        assert!(rf.malformed_slot(sibling), "reopened handle must re-read the header from disk");
        assert_eq!(rf.read_chunk(target, &mut scratch).unwrap(), Some(b"target".as_slice()));
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
