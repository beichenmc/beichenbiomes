//! Pure-Rust, read-only ZIP archive reader for Minecraft datapacks.
//!
//! Supports Stored (0) and Deflate (8) entries, Zip64 central directory and
//! per-entry extra fields, CRC-32 verification, path traversal rejection, and
//! strict per-entry and cumulative decompression budgets.

use std::io::Read;
use std::path::Path;

use flate2::read::DeflateDecoder;
use flate2::Crc;
use rustc_hash::FxHashMap;

/// Maximum `.zip` archive file size accepted for a single datapack (128 MiB).
pub const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum number of entries in a datapack archive.
pub const MAX_ENTRIES: usize = 32_768;
/// Maximum decompressed size of a single datapack entry (16 MiB).
pub const MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum cumulative decompressed bytes read from a single datapack (256 MiB).
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

const SIG_LOCAL_HEADER: u32 = 0x0403_4b50;
const SIG_CENTRAL_DIR: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;

/// Metadata for one normalized, non-directory file entry inside a ZIP archive.
#[derive(Debug, Clone)]
pub struct ZipEntry {
    /// Forward-slash-normalized relative path inside the archive.
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub local_header_offset: u64,
    pub encrypted: bool,
}

/// An indexed, in-memory read-only ZIP archive.
#[derive(Debug, Clone)]
pub struct ZipArchive {
    data: Vec<u8>,
    entries: Vec<ZipEntry>,
    index: FxHashMap<String, usize>,
}

impl ZipArchive {
    /// Open and index a `.zip` file from disk, rejecting symlinks and archives
    /// exceeding [`MAX_ARCHIVE_BYTES`].
    pub fn open(path: &Path) -> Result<Self, String> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("{}: refusing symlink datapack archive", path.display()));
        }
        if !meta.file_type().is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        if meta.len() > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "{}: archive size {} exceeds limit {}",
                path.display(),
                meta.len(),
                MAX_ARCHIVE_BYTES
            ));
        }
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_bytes(data).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Parse and index a ZIP archive from raw bytes (also the fuzzing entry point).
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        if data.len() as u64 > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "archive size {} exceeds limit {}",
                data.len(),
                MAX_ARCHIVE_BYTES
            ));
        }
        let entries = parse_central_directory(&data)?;
        let mut index = FxHashMap::with_capacity_and_hasher(entries.len(), Default::default());
        for (i, e) in entries.iter().enumerate() {
            index.insert(e.name.clone(), i);
        }
        Ok(Self { data, entries, index })
    }

    /// Lightweight check whether `path` is a readable non-symlink `.zip` archive
    /// containing a root `pack.mcmeta` entry.
    pub fn has_root_pack_mcmeta(path: &Path) -> bool {
        let Ok(archive) = Self::open(path) else {
            return false;
        };
        archive.contains("pack.mcmeta")
    }

    /// Whether the archive contains an entry with exact normalized path `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    /// All normalized, non-directory entries in archive order.
    pub fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }

    /// Inflate and CRC-verify an entry by normalized path with `max_bytes` cap.
    pub fn read_by_name(&self, name: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let &idx = self
            .index
            .get(name)
            .ok_or_else(|| format!("zip entry not found: {name}"))?;
        let mut budget = max_bytes;
        self.read_entry(&self.entries[idx], &mut budget, max_bytes)
    }

    /// Inflate and CRC-verify `entry`, debiting `remaining_budget` and clamping
    /// against `per_entry_max`.
    pub fn read_entry(
        &self,
        entry: &ZipEntry,
        remaining_budget: &mut u64,
        per_entry_max: u64,
    ) -> Result<Vec<u8>, String> {
        if entry.encrypted {
            return Err(format!("zip entry `{}` is encrypted", entry.name));
        }
        let effective_limit = per_entry_max.min(*remaining_budget);
        if entry.uncompressed_size > effective_limit {
            return Err(format!(
                "zip entry `{}` uncompressed size {} exceeds limit {}",
                entry.name, entry.uncompressed_size, effective_limit
            ));
        }

        let data = &self.data;
        let off = usize::try_from(entry.local_header_offset)
            .map_err(|_| format!("local header offset overflow for `{}`", entry.name))?;
        let hdr_end = off
            .checked_add(30)
            .ok_or_else(|| format!("local header offset overflow for `{}`", entry.name))?;
        if hdr_end > data.len() || u32_at(data, off)? != SIG_LOCAL_HEADER {
            return Err(format!("bad local header for `{}`", entry.name));
        }
        let local_flags = u16_at(data, off + 6)?;
        if local_flags & 1 != 0 {
            return Err(format!("zip entry `{}` is encrypted", entry.name));
        }
        let name_len = u16_at(data, off + 26)? as usize;
        let extra_len = u16_at(data, off + 28)? as usize;
        let comp_size = usize::try_from(entry.compressed_size)
            .map_err(|_| format!("compressed size overflow for `{}`", entry.name))?;
        let start = hdr_end
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .ok_or_else(|| format!("local header length overflow for `{}`", entry.name))?;
        let end = start
            .checked_add(comp_size)
            .ok_or_else(|| format!("compressed range overflow for `{}`", entry.name))?;
        if end > data.len() {
            return Err(format!("truncated zip entry `{}`", entry.name));
        }

        let compressed = &data[start..end];
        let out = match entry.method {
            0 => {
                if compressed.len() as u64 > effective_limit {
                    return Err(format!(
                        "zip entry `{}` exceeds {} bytes",
                        entry.name, effective_limit
                    ));
                }
                compressed.to_vec()
            }
            8 => {
                let mut out = Vec::with_capacity(
                    usize::try_from(entry.uncompressed_size.min(64 * 1024)).unwrap_or(0),
                );
                DeflateDecoder::new(compressed)
                    .take(effective_limit.saturating_add(1))
                    .read_to_end(&mut out)
                    .map_err(|e| format!("inflate `{}`: {e}", entry.name))?;
                if out.len() as u64 > effective_limit {
                    return Err(format!(
                        "zip entry `{}` exceeds {} bytes decompressed",
                        entry.name, effective_limit
                    ));
                }
                out
            }
            other => {
                return Err(format!(
                    "unsupported zip compression method {other} for `{}`",
                    entry.name
                ));
            }
        };

        if out.len() as u64 != entry.uncompressed_size {
            return Err(format!(
                "zip entry `{}` size mismatch: header={}, actual={}",
                entry.name,
                entry.uncompressed_size,
                out.len()
            ));
        }

        let mut crc = Crc::new();
        crc.update(&out);
        if crc.sum() != entry.crc32 {
            return Err(format!(
                "zip entry `{}` CRC-32 mismatch: expected {:#010x}, got {:#010x}",
                entry.name,
                entry.crc32,
                crc.sum()
            ));
        }

        *remaining_budget = remaining_budget.saturating_sub(out.len() as u64);
        Ok(out)
    }
}

/// Normalize and validate a ZIP entry path.
///
/// Returns `Ok(None)` for directory entries or macOS resource-fork metadata
/// (`__MACOSX/...`), `Ok(Some(clean))` for a safe forward-slash relative path,
/// and `Err` for path-traversal or malformed paths.
pub fn normalize_zip_path(raw: &str) -> Result<Option<String>, String> {
    if raw.bytes().any(|b| b == 0) {
        return Err("zip entry path contains NUL byte".into());
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(format!("zip entry `{raw}` has absolute path"));
    }
    // Directory entry.
    if replaced.ends_with('/') {
        return Ok(None);
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("zip entry `{raw}` contains path traversal `..`"));
        }
        if parts.is_empty() && seg.contains(':') {
            return Err(format!("zip entry `{raw}` contains drive or colon prefix"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Ok(None);
    }
    if parts[0] == "__MACOSX" {
        return Ok(None);
    }
    Ok(Some(parts.join("/")))
}

fn parse_central_directory(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
    if data.len() < 22 {
        return Err("not a zip: shorter than EOCD record".into());
    }
    let search_start = data.len().saturating_sub(65_557);
    let eocd = (search_start..=data.len() - 22)
        .rev()
        .find(|&i| {
            u32_at(data, i).ok() == Some(SIG_EOCD)
                && u16_at(data, i + 20)
                    .ok()
                    .is_some_and(|comment_len| i + 22 + comment_len as usize == data.len())
        })
        .ok_or("not a zip: no valid end-of-central-directory record")?;

    let disk_no = u16_at(data, eocd + 4)?;
    let cd_disk = u16_at(data, eocd + 6)?;
    let mut count = u16_at(data, eocd + 10)? as u64;
    let mut cd_size = u32_at(data, eocd + 12)? as u64;
    let mut cd_offset = u32_at(data, eocd + 16)? as u64;

    if disk_no != 0 && disk_no != 0xffff || cd_disk != 0 && cd_disk != 0xffff {
        return Err("multi-disk zip archives are not supported".into());
    }

    // Zip64 EOCD locator sits 20 bytes before EOCD when present.
    if eocd >= 20 && u32_at(data, eocd - 20)? == SIG_ZIP64_LOCATOR {
        let z64_off = usize::try_from(u64_at(data, eocd - 12)?)
            .map_err(|_| "zip64 EOCD offset overflow")?;
        let z64_end = z64_off
            .checked_add(56)
            .ok_or("zip64 EOCD offset overflow")?;
        if z64_end > data.len() || u32_at(data, z64_off)? != SIG_ZIP64_EOCD {
            return Err("corrupt zip64 EOCD record".into());
        }
        if count == 0xffff {
            count = u64_at(data, z64_off + 32)?;
        }
        if cd_size == 0xffff_ffff {
            cd_size = u64_at(data, z64_off + 40)?;
        }
        if cd_offset == 0xffff_ffff {
            cd_offset = u64_at(data, z64_off + 48)?;
        }
    } else if count == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
        return Err("zip64 sentinel without zip64 EOCD locator".into());
    }

    let count = usize::try_from(count).map_err(|_| "zip entry count overflow")?;
    if count > MAX_ENTRIES {
        return Err(format!("zip entry count {count} exceeds limit {MAX_ENTRIES}"));
    }
    let cd_offset = usize::try_from(cd_offset).map_err(|_| "zip CD offset overflow")?;
    let cd_size = usize::try_from(cd_size).map_err(|_| "zip CD size overflow")?;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or("zip central directory range overflow")?;
    if cd_end > data.len() {
        return Err("corrupt zip: central directory extends past EOF".into());
    }
    let max_possible = cd_size / 46;
    if count > max_possible {
        return Err(format!(
            "corrupt zip: central directory count {count} exceeds max possible {max_possible}"
        ));
    }

    let mut out = Vec::with_capacity(count.min(4096));
    let mut p = cd_offset;
    for _ in 0..count {
        let fixed_end = p
            .checked_add(46)
            .ok_or_else(|| format!("zip CD offset overflow at {p}"))?;
        if fixed_end > cd_end || u32_at(data, p)? != SIG_CENTRAL_DIR {
            return Err(format!("corrupt zip central directory entry at {p}"));
        }
        let flags = u16_at(data, p + 8)?;
        let method = u16_at(data, p + 10)?;
        let crc32 = u32_at(data, p + 16)?;
        let mut compressed_size = u32_at(data, p + 20)? as u64;
        let mut uncompressed_size = u32_at(data, p + 24)? as u64;
        let name_len = u16_at(data, p + 28)? as usize;
        let extra_len = u16_at(data, p + 30)? as usize;
        let comment_len = u16_at(data, p + 32)? as usize;
        let mut local_header_offset = u32_at(data, p + 42)? as u64;

        let name_end = fixed_end
            .checked_add(name_len)
            .ok_or_else(|| format!("zip name length overflow at {p}"))?;
        let extra_end = name_end
            .checked_add(extra_len)
            .ok_or_else(|| format!("zip extra length overflow at {p}"))?;
        let next_p = extra_end
            .checked_add(comment_len)
            .ok_or_else(|| format!("zip comment length overflow at {p}"))?;
        if next_p > cd_end {
            return Err(format!("truncated zip central directory entry at {p}"));
        }

        let raw_name = std::str::from_utf8(&data[fixed_end..name_end])
            .map(|s| s.to_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(&data[fixed_end..name_end]).into_owned());

        // Zip64 extra field (ID 0x0001): fields appear strictly in order:
        // uncompressed_size (8), compressed_size (8), local_header_offset (8), disk_start (4)
        // — each present only when the corresponding 32-bit/16-bit header field is all-ones.
        let extra = &data[name_end..extra_end];
        let mut e = 0usize;
        while e.checked_add(4).is_some_and(|hdr| hdr <= extra.len()) {
            let id = u16_at(extra, e)?;
            let size = u16_at(extra, e + 2)? as usize;
            let body_start = e + 4;
            let Some(body_end) = body_start.checked_add(size) else {
                break;
            };
            if body_end > extra.len() {
                break;
            }
            if id == 0x0001 {
                let body = &extra[body_start..body_end];
                let mut b = 0usize;
                if uncompressed_size == 0xffff_ffff && b + 8 <= body.len() {
                    uncompressed_size = u64_at(body, b)?;
                    b += 8;
                }
                if compressed_size == 0xffff_ffff && b + 8 <= body.len() {
                    compressed_size = u64_at(body, b)?;
                    b += 8;
                }
                if local_header_offset == 0xffff_ffff && b + 8 <= body.len() {
                    local_header_offset = u64_at(body, b)?;
                }
            }
            e = body_end;
        }

        if let Some(name) = normalize_zip_path(&raw_name)? {
            out.push(ZipEntry {
                name,
                method,
                crc32,
                compressed_size,
                uncompressed_size,
                local_header_offset,
                encrypted: (flags & 1) != 0,
            });
        }
        p = next_p;
    }
    Ok(out)
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    let slice = b
        .get(o..o.checked_add(2).ok_or("zip u16 offset overflow")?)
        .ok_or("truncated zip u16")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    let slice = b
        .get(o..o.checked_add(4).ok_or("zip u32 offset overflow")?)
        .ok_or("truncated zip u32")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u64_at(b: &[u8], o: usize) -> Result<u64, String> {
    let slice = b
        .get(o..o.checked_add(8).ok_or("zip u64 offset overflow")?)
        .ok_or("truncated zip u64")?;
    let mut v = [0u8; 8];
    v.copy_from_slice(slice);
    Ok(u64::from_le_bytes(v))
}

/// Build an in-memory ZIP archive (stored or deflated) — useful for tests and tools.
pub fn build_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, content, deflate) in entries {
        let local_offset = out.len() as u32;
        let mut crc = Crc::new();
        crc.update(content);
        let crc32 = crc.sum();
        let (method, payload): (u16, Vec<u8>) = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(content).expect("deflate write");
            (8, enc.finish().expect("deflate finish"))
        } else {
            (0, content.to_vec())
        };
        let name_bytes = name.as_bytes();
        // Local file header
        out.extend_from_slice(&SIG_LOCAL_HEADER.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mtime
        out.extend_from_slice(&0u16.to_le_bytes()); // mdate
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&payload);

        // Central directory header
        cd.extend_from_slice(&SIG_CENTRAL_DIR.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // mtime
        cd.extend_from_slice(&0u16.to_le_bytes()); // mdate
        cd.extend_from_slice(&crc32.to_le_bytes());
        cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(content.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    // EOCD
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk no
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_stored_and_deflated_entries() {
        let bytes = build_zip(&[
            ("pack.mcmeta", br#"{"pack":{"description":"hi","min_format":1,"max_format":200}}"#, false),
            ("data/test/loot_table/blocks/stone.json", br#"{"pools":[]}"#, true),
            ("__MACOSX/._pack.mcmeta", b"junk", false),
            ("data/test/", b"", false),
        ]);
        let z = ZipArchive::from_bytes(bytes).expect("parse zip");
        assert!(z.contains("pack.mcmeta"));
        assert!(z.contains("data/test/loot_table/blocks/stone.json"));
        assert!(!z.contains("__MACOSX/._pack.mcmeta"));
        assert_eq!(
            z.read_by_name("data/test/loot_table/blocks/stone.json", MAX_ENTRY_BYTES)
                .unwrap(),
            br#"{"pools":[]}"#
        );
    }

    #[test]
    fn rejects_crc_corruption() {
        let mut bytes = build_zip(&[("pack.mcmeta", b"hello world", false)]);
        // Flip a byte inside the stored payload ("hello world").
        let pos = bytes.windows(11).position(|w| w == b"hello world").unwrap();
        bytes[pos] ^= 0xff;
        let z = ZipArchive::from_bytes(bytes).expect("central dir still intact");
        let err = z.read_by_name("pack.mcmeta", MAX_ENTRY_BYTES).unwrap_err();
        assert!(err.contains("CRC-32"), "expected CRC error, got: {err}");
    }

    #[test]
    fn rejects_path_traversal_and_absolute_paths() {
        assert!(normalize_zip_path("../evil.json").is_err());
        assert!(normalize_zip_path("data/../../evil.json").is_err());
        assert!(normalize_zip_path("/etc/passwd").is_err());
        assert!(normalize_zip_path("C:\\evil.json").is_err());
        assert!(normalize_zip_path("data/foo\0bar.json").is_err());
        assert_eq!(
            normalize_zip_path("./data\\test\\loot_table/a.json").unwrap(),
            Some("data/test/loot_table/a.json".to_string())
        );
    }

    #[test]
    fn rejects_zip_bomb_over_budget() {
        let big = vec![b'A'; 64 * 1024];
        let bytes = build_zip(&[("bomb.json", &big, true)]);
        let z = ZipArchive::from_bytes(bytes).unwrap();
        assert!(z.read_by_name("bomb.json", 1024).is_err());
        assert_eq!(z.read_by_name("bomb.json", 128 * 1024).unwrap().len(), 64 * 1024);
    }

    #[test]
    fn parses_zip64_eocd_and_extra_field() {
        // Build a synthetic archive whose EOCD uses 0xFFFF / 0xFFFFFFFF sentinels
        // backed by a Zip64 EOCD record + locator and per-entry Zip64 extra field.
        let content = b"zip64 payload";
        let mut crc = Crc::new();
        crc.update(content);
        let crc32 = crc.sum();
        let name = b"pack.mcmeta";

        let mut out = Vec::new();
        // Local header at offset 0
        out.extend_from_slice(&SIG_LOCAL_HEADER.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(content);

        // Central directory with Zip64 extra field for uncompressed + compressed + offset
        let cd_offset = out.len() as u64;
        let mut extra = Vec::new();
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&24u16.to_le_bytes());
        extra.extend_from_slice(&(content.len() as u64).to_le_bytes());
        extra.extend_from_slice(&(content.len() as u64).to_le_bytes());
        extra.extend_from_slice(&0u64.to_le_bytes());

        let mut cd = Vec::new();
        cd.extend_from_slice(&SIG_CENTRAL_DIR.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&crc32.to_le_bytes());
        cd.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // compressed sentinel
        cd.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // uncompressed sentinel
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // offset sentinel
        cd.extend_from_slice(name);
        cd.extend_from_slice(&extra);
        let cd_size = cd.len() as u64;
        out.extend_from_slice(&cd);

        // Zip64 EOCD record (56 bytes)
        let z64_off = out.len() as u64;
        out.extend_from_slice(&SIG_ZIP64_EOCD.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes()); // size of remaining record
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u64.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());

        // Zip64 EOCD locator (20 bytes)
        out.extend_from_slice(&SIG_ZIP64_LOCATOR.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&z64_off.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());

        // Classic EOCD with sentinels
        out.extend_from_slice(&SIG_EOCD.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0xffffu16.to_le_bytes());
        out.extend_from_slice(&0xffffu16.to_le_bytes());
        out.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        out.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        let z = ZipArchive::from_bytes(out).expect("parse zip64");
        assert_eq!(z.read_by_name("pack.mcmeta", MAX_ENTRY_BYTES).unwrap(), content);
    }
}
