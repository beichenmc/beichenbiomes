//! Minimal read-only ZIP reader for Mojang server JARs (stored + deflated + Zip64).

use std::io::Read;

use flate2::read::DeflateDecoder;

use crate::Res;

#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub compressed_size: u64,
    pub local_header_offset: u64,
}

fn u16_at(b: &[u8], o: usize) -> Res<u16> {
    let slice = b
        .get(o..o.checked_add(2).ok_or("zip u16 offset overflow")?)
        .ok_or("truncated zip u16")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(b: &[u8], o: usize) -> Res<u32> {
    let slice = b
        .get(o..o.checked_add(4).ok_or("zip u32 offset overflow")?)
        .ok_or("truncated zip u32")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u64_at(b: &[u8], o: usize) -> Res<u64> {
    let slice = b
        .get(o..o.checked_add(8).ok_or("zip u64 offset overflow")?)
        .ok_or("truncated zip u64")?;
    let mut v = [0u8; 8];
    v.copy_from_slice(slice);
    Ok(u64::from_le_bytes(v))
}

/// Upper bound on a single decompressed ZIP entry extracted from a Mojang JAR (128 MiB).
pub const MAX_ZIP_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

pub fn read_central_directory(data: &[u8]) -> Res<Vec<ZipEntry>> {
    if data.len() < 22 {
        return Err("not a zip: input shorter than EOCD record".into());
    }
    let eocd = (0..=data.len() - 22)
        .rev()
        .find(|&i| u32_at(data, i).ok() == Some(0x0605_4b50))
        .ok_or("not a zip: no end-of-central-directory record")?;
    let count = u16_at(data, eocd + 10)? as usize;
    let offset = u32_at(data, eocd + 16)? as usize;
    if offset == 0xffff_ffff {
        return Err("zip64 central directory offset not supported".into());
    }
    if offset > data.len() {
        return Err("corrupt zip: central directory offset past EOF".into());
    }
    let max_possible = (data.len() - offset) / 46;
    if count > max_possible {
        return Err(format!(
            "corrupt zip: central directory count {count} exceeds max possible {max_possible}"
        ));
    }
    let mut out = Vec::with_capacity(count.min(4096));
    let mut p = offset;
    for _ in 0..count {
        let fixed_end = p
            .checked_add(46)
            .ok_or_else(|| format!("zip central directory offset overflow at {p}"))?;
        if fixed_end > data.len() || u32_at(data, p)? != 0x0201_4b50 {
            return Err(format!("corrupt zip central directory entry at {p}"));
        }
        let method = u16_at(data, p + 10)?;
        let mut compressed_size = u32_at(data, p + 20)? as u64;
        let mut local_header_offset = u32_at(data, p + 42)? as u64;
        let name_len = u16_at(data, p + 28)? as usize;
        let extra_len = u16_at(data, p + 30)? as usize;
        let comment_len = u16_at(data, p + 32)? as usize;
        let name_end = fixed_end
            .checked_add(name_len)
            .ok_or_else(|| format!("zip name length overflow at {p}"))?;
        let extra_end = name_end
            .checked_add(extra_len)
            .ok_or_else(|| format!("zip extra length overflow at {p}"))?;
        let next_p = extra_end
            .checked_add(comment_len)
            .ok_or_else(|| format!("zip comment length overflow at {p}"))?;
        if next_p > data.len() {
            return Err(format!("truncated zip central directory entry at {p}"));
        }
        let name = String::from_utf8_lossy(&data[fixed_end..name_end]).into_owned();
        let extra = &data[name_end..extra_end];
        let mut e = 0usize;
        while e.checked_add(4).is_some_and(|hdr| hdr <= extra.len()) {
            let id = u16_at(extra, e)?;
            let size = u16_at(extra, e + 2)? as usize;
            let body_start = e + 4;
            let Some(body_end) = body_start.checked_add(size) else {
                break;
            };
            let body = &extra[body_start..body_end.min(extra.len())];
            if id == 0x0001 {
                let mut b = 0usize;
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
        out.push(ZipEntry {
            name,
            method,
            compressed_size,
            local_header_offset,
        });
        p = next_p;
    }
    Ok(out)
}

pub fn read_entry(data: &[u8], entry: &ZipEntry) -> Res<Vec<u8>> {
    read_entry_with_limit(data, entry, MAX_ZIP_ENTRY_BYTES)
}

pub fn read_entry_with_limit(data: &[u8], entry: &ZipEntry, max_bytes: u64) -> Res<Vec<u8>> {
    let off = usize::try_from(entry.local_header_offset)
        .map_err(|_| format!("local header offset overflow for {}", entry.name))?;
    let hdr_end = off
        .checked_add(30)
        .ok_or_else(|| format!("local header offset overflow for {}", entry.name))?;
    if hdr_end > data.len() || u32_at(data, off)? != 0x0403_4b50 {
        return Err(format!("bad local header for {}", entry.name));
    }
    let name_len = u16_at(data, off + 26)? as usize;
    let extra_len = u16_at(data, off + 28)? as usize;
    let comp_size = usize::try_from(entry.compressed_size)
        .map_err(|_| format!("compressed size overflow for {}", entry.name))?;
    let start = hdr_end
        .checked_add(name_len)
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(|| format!("local header length overflow for {}", entry.name))?;
    let end = start
        .checked_add(comp_size)
        .ok_or_else(|| format!("compressed range overflow for {}", entry.name))?;
    if end > data.len() {
        return Err(format!("truncated entry {}", entry.name));
    }
    let slice = &data[start..end];
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    match entry.method {
        0 => {
            if slice.len() > limit {
                return Err(format!("zip entry {} exceeds {max_bytes} bytes", entry.name));
            }
            Ok(slice.to_vec())
        }
        8 => {
            let mut out = Vec::new();
            DeflateDecoder::new(slice)
                .take(max_bytes.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| format!("inflate {}: {e}", entry.name))?;
            if out.len() as u64 > max_bytes {
                return Err(format!(
                    "zip entry {} exceeds {max_bytes} bytes decompressed",
                    entry.name
                ));
            }
            Ok(out)
        }
        other => Err(format!("unsupported zip compression method {other} for {}", entry.name)),
    }
}

pub fn find_entry<'a>(entries: &'a [ZipEntry], name: &str) -> Option<&'a ZipEntry> {
    entries.iter().find(|e| e.name == name)
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn truncated_central_directory_and_zip64_overflow_return_err_not_panic() {
        // Truncated EOCD pointing to an entry whose name_len exceeds buffer.
        let mut data = vec![0u8; 64];
        data[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        data[28..30].copy_from_slice(&1000u16.to_le_bytes()); // name_len = 1000 > data.len()
        // EOCD at offset 42
        data[42..46].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        data[52..54].copy_from_slice(&1u16.to_le_bytes()); // count = 1
        data[58..62].copy_from_slice(&0u32.to_le_bytes()); // offset = 0
        assert!(read_central_directory(&data).is_err());

        // Zip64 compressed_size = u64::MAX must return Err, not panic on overflow.
        let mut local = vec![0u8; 40];
        local[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        let entry = ZipEntry {
            name: "evil.json".into(),
            method: 0,
            compressed_size: u64::MAX,
            local_header_offset: 0,
        };
        assert!(read_entry(&local, &entry).is_err());
    }

    #[test]
    fn rejects_zip_bomb_exceeding_decompressed_limit() {
        use flate2::write::DeflateEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&vec![0u8; 64 * 1024]).unwrap();
        let compressed = enc.finish().unwrap();

        let mut buf = Vec::new();
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 26]);
        buf.extend_from_slice(&compressed);

        let entry = ZipEntry {
            name: "bomb.bin".into(),
            method: 8,
            compressed_size: compressed.len() as u64,
            local_header_offset: 0,
        };
        assert!(read_entry_with_limit(&buf, &entry, 1024).is_err());
        assert_eq!(read_entry_with_limit(&buf, &entry, 128 * 1024).unwrap().len(), 64 * 1024);
    }
}
