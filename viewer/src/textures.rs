//! Runtime official Minecraft block texture loader + local disk cache.
//!
//! Zero Mojang assets are shipped in the repo or binary. At runtime:
//! 1. Checks the locally cached RGBA atlas (`< 1 ms`, no network).
//! 2. Extracts block PNGs from a user-supplied local Minecraft `client.jar` / ZIP.
//!    No network access is performed by this module.
//! 3. Falls back to the procedural atlas when no cached/loadable jar is present.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use beichen_seedmap::atlas::{
    ATLAS_BYTES, ATLAS_COLS, ATLAS_W, JAR_GRASS_SIDE_OVERLAY, JAR_TILE_PATHS, T_GRASS_SIDE,
    T_WATER, TILE_PX, build_procedural_atlas_rgba, default_cached_atlas_path, load_best_atlas_rgba,
};
use flate2::read::DeflateDecoder;

// Hard limits for hostile/malformed user-supplied archives (bounded memory + CPU).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CD_ENTRIES: usize = 100_000;
const MAX_BLOCK_ENTRIES: usize = 4096;
const MAX_NAME_LEN: usize = 512;
const MAX_ENTRY_COMPRESSED: usize = 512 * 1024;
const MAX_ENTRY_DECOMPRESSED: usize = 512 * 1024;
const MAX_TOTAL_DECOMPRESSED: usize = 8 * 1024 * 1024;
const MAX_PNG_WIDTH: u32 = 128;
const MAX_PNG_HEIGHT: u32 = 4096;
const MAX_PNG_PIXELS: u64 = 262_144;
const MAX_TOTAL_PIXELS: u64 = 2_000_000;
const MIN_REQUIRED_TILES: usize = 10;

/// Status returned when an atlas load completes on the background thread.
pub struct LoadedAtlas {
    pub rgba: Vec<u8>,
    pub official: bool,
    pub label: String,
}

#[derive(Clone, Copy)]
struct ZipEntry {
    data_start: usize,
    comp_size: usize,
    method: u16,
}

/// Best-effort local scan for an already-installed Minecraft 26.4 client `.jar`
/// (official launcher, PrismLauncher, MultiMC, Modrinth App). Never touches the network.
pub fn find_local_minecraft_264_jar() -> Option<PathBuf> {
    let mut search_roots = Vec::new();
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        let base = PathBuf::from(appdata);
        search_roots.push(base.join(".minecraft").join("versions"));
        search_roots.push(
            base.join("PrismLauncher")
                .join("libraries")
                .join("com")
                .join("mojang")
                .join("minecraft"),
        );
        search_roots.push(
            base.join("MultiMC")
                .join("libraries")
                .join("com")
                .join("mojang")
                .join("minecraft"),
        );
        search_roots.push(base.join("ModrinthApp").join("meta").join("versions"));
    }
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        let base = PathBuf::from(home);
        search_roots.push(base.join(".minecraft/versions"));
        search_roots.push(base.join(".local/share/PrismLauncher/libraries/com/mojang/minecraft"));
    }

    let mut candidates: Vec<(u8, String, PathBuf)> = Vec::new();
    for root in search_roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            if !dir_name.starts_with("26.4") {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if !p.is_file() {
                    continue;
                }
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if !ext.eq_ignore_ascii_case("jar") {
                    continue;
                }
                let Ok(meta) = file.metadata() else {
                    continue;
                };
                // Real Minecraft client JARs are > 5 MB (excludes tiny helper/mapper jars).
                if meta.len() < 5 * 1024 * 1024 || meta.len() > MAX_ARCHIVE_BYTES {
                    continue;
                }
                let fname = file.file_name().to_string_lossy().to_ascii_lowercase();
                let prio = if dir_name == "26.4.1" || fname.contains("26.4.1") {
                    0
                } else if dir_name == "26.4" || fname == "26.4.jar" {
                    1
                } else {
                    2
                };
                candidates.push((prio, dir_name.clone(), p));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|(_, _, p)| p)
}

/// Load official Minecraft block textures from the local cache or a user-supplied
/// local `.jar` / ZIP archive. Never performs network access.
pub fn load_official_atlas(local_jar: Option<&Path>) -> Result<LoadedAtlas, String> {
    if let Some(jar_path) = local_jar {
        let meta =
            std::fs::metadata(jar_path).map_err(|e| format!("read {}: {e}", jar_path.display()))?;
        if meta.len() < 22 {
            return Err(format!(
                "{} is too small to be a ZIP archive",
                jar_path.display()
            ));
        }
        if meta.len() > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "{} is too large ({} bytes; limit {} bytes)",
                jar_path.display(),
                meta.len(),
                MAX_ARCHIVE_BYTES
            ));
        }
        let bytes =
            std::fs::read(jar_path).map_err(|e| format!("read {}: {e}", jar_path.display()))?;
        if bytes.len() > MAX_ARCHIVE_BYTES as usize {
            return Err(format!(
                "{} is too large ({} bytes; limit {} bytes)",
                jar_path.display(),
                bytes.len(),
                MAX_ARCHIVE_BYTES
            ));
        }
        let rgba =
            build_atlas_from_jar(&bytes).map_err(|e| format!("{}: {e}", jar_path.display()))?;
        save_cache(&rgba);
        return Ok(LoadedAtlas {
            rgba,
            official: true,
            label: format!(
                "Loaded official textures from {}",
                jar_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("client.jar")
            ),
        });
    }

    // Instant local cache check (< 1 ms, no network); the crate verifies and
    // upgrades legacy cached tiles before handing the atlas back.
    let (rgba, official) = load_best_atlas_rgba();
    if official {
        return Ok(LoadedAtlas {
            rgba,
            official: true,
            label: "Official block textures (cached)".into(),
        });
    }

    Err("no local client.jar supplied and no cached official texture atlas".into())
}

fn save_cache(rgba: &[u8]) {
    if rgba.len() != ATLAS_BYTES {
        return;
    }
    if let Some(path) = default_cached_atlas_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, rgba);
    }
}

#[inline]
fn read_u16_le(bytes: &[u8], pos: usize) -> Option<u16> {
    let slice = bytes.get(pos..pos.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(bytes: &[u8], pos: usize) -> Option<u32> {
    let slice = bytes.get(pos..pos.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Locate a local file header and validate its header/data bounds.
fn locate_local_entry(
    bytes: &[u8],
    lfh_off: usize,
    comp_size: usize,
    method: u16,
) -> Result<ZipEntry, String> {
    let header_end = lfh_off
        .checked_add(30)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| "ZIP local file header out of bounds".to_string())?;
    if read_u32_le(bytes, lfh_off) != Some(0x0403_4b50) {
        return Err("invalid ZIP local file header signature".into());
    }
    let name_len = read_u16_le(bytes, lfh_off + 26)
        .ok_or_else(|| "truncated ZIP local file header".to_string())? as usize;
    let extra_len = read_u16_le(bytes, lfh_off + 28)
        .ok_or_else(|| "truncated ZIP local file header".to_string())? as usize;
    let data_start = header_end
        .checked_add(name_len)
        .and_then(|v| v.checked_add(extra_len))
        .filter(|&start| start <= bytes.len())
        .ok_or_else(|| "ZIP local file data out of bounds".to_string())?;
    if comp_size > MAX_ENTRY_COMPRESSED {
        return Err(format!(
            "ZIP entry compressed size {comp_size} exceeds limit {MAX_ENTRY_COMPRESSED}"
        ));
    }
    let data_end = data_start
        .checked_add(comp_size)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| "ZIP entry data out of bounds".to_string())?;
    Ok(ZipEntry {
        data_start,
        comp_size: data_end - data_start,
        method,
    })
}

/// Index `assets/minecraft/textures/block/*.png` entries via the central directory.
fn index_zip_entries(bytes: &[u8]) -> Result<HashMap<String, ZipEntry>, String> {
    if bytes.len() < 22 {
        return Err("file is too small to be a ZIP archive".into());
    }
    let min_eocd = bytes.len().saturating_sub(22 + 0xFFFF);
    let max_eocd = bytes.len() - 22;
    let mut eocd = None;
    for i in (min_eocd..=max_eocd).rev() {
        if read_u32_le(bytes, i) == Some(0x0605_4b50) {
            eocd = Some(i);
            break;
        }
    }
    let ep =
        eocd.ok_or_else(|| "not a ZIP archive (missing end of central directory)".to_string())?;
    let total_entries =
        read_u16_le(bytes, ep + 10).ok_or_else(|| "truncated ZIP end record".to_string())? as usize;
    let cd_size =
        read_u32_le(bytes, ep + 12).ok_or_else(|| "truncated ZIP end record".to_string())? as usize;
    let cd_off =
        read_u32_le(bytes, ep + 16).ok_or_else(|| "truncated ZIP end record".to_string())? as usize;
    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
        return Err("ZIP64 archives are not supported".into());
    }
    if total_entries > MAX_CD_ENTRIES {
        return Err(format!(
            "ZIP central directory has {total_entries} entries (limit {MAX_CD_ENTRIES})"
        ));
    }
    let cd_end = cd_off
        .checked_add(cd_size)
        .filter(|&end| end <= bytes.len() && cd_off <= end)
        .ok_or_else(|| "ZIP central directory out of bounds".to_string())?;

    let mut entries = HashMap::new();
    let mut pos = cd_off;
    let mut count = 0usize;
    while pos < cd_end {
        if count >= MAX_CD_ENTRIES {
            return Err("ZIP central directory entry limit exceeded".into());
        }
        let header_end = pos
            .checked_add(46)
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?;
        if read_u32_le(bytes, pos) != Some(0x0201_4b50) {
            return Err("corrupt ZIP central directory signature".into());
        }
        let method = read_u16_le(bytes, pos + 10)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?;
        let comp_size = read_u32_le(bytes, pos + 20)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let uncomp_size = read_u32_le(bytes, pos + 24)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let name_len = read_u16_le(bytes, pos + 28)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let extra_len = read_u16_le(bytes, pos + 30)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let comment_len = read_u16_le(bytes, pos + 32)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let lfh_off = read_u32_le(bytes, pos + 42)
            .ok_or_else(|| "truncated ZIP central directory entry".to_string())?
            as usize;
        let name_start = header_end;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "ZIP entry name out of bounds".to_string())?;
        let entry_end = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "ZIP central directory entry out of bounds".to_string())?;

        if let Ok(name) = std::str::from_utf8(&bytes[name_start..name_end]) {
            if name.starts_with("assets/minecraft/textures/block/") && name.ends_with(".png") {
                if name.len() > MAX_NAME_LEN {
                    return Err("ZIP texture entry name exceeds limit".into());
                }
                if method != 0 && method != 8 {
                    return Err(format!(
                        "unsupported ZIP compression method {method} for {name}"
                    ));
                }
                if uncomp_size > MAX_ENTRY_DECOMPRESSED {
                    return Err(format!(
                        "ZIP texture entry {name} declares {uncomp_size} bytes (limit {MAX_ENTRY_DECOMPRESSED})"
                    ));
                }
                if entries.len() >= MAX_BLOCK_ENTRIES {
                    return Err("too many block texture entries in archive".into());
                }
                let entry = locate_local_entry(bytes, lfh_off, comp_size, method)?;
                entries.insert(name.to_string(), entry);
            }
        }

        pos = entry_end;
        count += 1;
    }

    Ok(entries)
}

fn extract_entry(bytes: &[u8], entry: ZipEntry, max_out: usize) -> Result<Vec<u8>, String> {
    if entry.comp_size > MAX_ENTRY_COMPRESSED {
        return Err("ZIP entry exceeds compressed size limit".into());
    }
    let slice = bytes
        .get(entry.data_start..entry.data_start + entry.comp_size)
        .ok_or_else(|| "ZIP entry data out of bounds".to_string())?;
    match entry.method {
        0 => {
            if slice.len() > max_out {
                return Err("ZIP entry exceeds decompression limit".into());
            }
            Ok(slice.to_vec())
        }
        8 => {
            let mut out = Vec::new();
            let mut dec = DeflateDecoder::new(slice).take((max_out as u64).saturating_add(1));
            dec.read_to_end(&mut out)
                .map_err(|e| format!("ZIP deflate error: {e}"))?;
            if out.len() > max_out {
                return Err("ZIP entry exceeds decompression limit".into());
            }
            Ok(out)
        }
        method => Err(format!("unsupported ZIP compression method {method}")),
    }
}

fn extract_with_budget(
    bytes: &[u8],
    entry: ZipEntry,
    total: &mut usize,
) -> Result<Vec<u8>, String> {
    let remaining = MAX_TOTAL_DECOMPRESSED.saturating_sub(*total);
    if remaining == 0 {
        return Err("archive decompression limit exceeded".into());
    }
    let limit = MAX_ENTRY_DECOMPRESSED.min(remaining);
    let out = extract_entry(bytes, entry, limit)?;
    *total += out.len();
    Ok(out)
}

fn png_dimensions(png_bytes: &[u8]) -> Option<(u32, u32)> {
    if png_bytes.len() < 24 || !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    if png_bytes.get(12..16) != Some(&b"IHDR"[..]) {
        return None;
    }
    let w = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let h = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    Some((w, h))
}

fn decode_16x16_rgba(png_bytes: &[u8], pixel_budget: &mut u64) -> Option<Vec<u8>> {
    let (w, h) = png_dimensions(png_bytes)?;
    if w == 0 || h == 0 || w > MAX_PNG_WIDTH || h > MAX_PNG_HEIGHT {
        return None;
    }
    let pixels = u64::from(w).checked_mul(u64::from(h))?;
    if pixels > MAX_PNG_PIXELS || pixels > *pixel_budget {
        return None;
    }
    *pixel_budget -= pixels;
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).ok()?;
    if img.width() != w || img.height() != h {
        return None;
    }
    let rgba = img.to_rgba8();
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    if w == 0 || h == 0 || rgba.as_raw().len() < w * h * 4 {
        return None;
    }
    let mut tile = vec![0u8; TILE_PX * TILE_PX * 4];
    let raw = rgba.as_raw();
    // Sample top-left frame (handles animated vertical strips like water_still.png / lava_still.png!).
    let frame_w = w.min(h);
    for y in 0..TILE_PX {
        let sy = (y * frame_w / TILE_PX).min(h - 1);
        for x in 0..TILE_PX {
            let sx = (x * frame_w / TILE_PX).min(w - 1);
            let src = (sy * w + sx) * 4;
            let dst = (y * TILE_PX + x) * 4;
            let pixel = raw.get(src..src + 4)?;
            let slot = tile.get_mut(dst..dst + 4)?;
            slot.copy_from_slice(pixel);
        }
    }
    Some(tile)
}

fn blit_tile(atlas: &mut [u8], tile_id: u8, tile_rgba: &[u8]) {
    let t = tile_id as usize;
    let dx = (t % ATLAS_COLS) * TILE_PX;
    let dy = (t / ATLAS_COLS) * TILE_PX;
    for y in 0..TILE_PX {
        let src_row = y * TILE_PX * 4;
        let dst_row = ((dy + y) * ATLAS_W + dx) * 4;
        let Some(src) = tile_rgba.get(src_row..src_row + TILE_PX * 4) else {
            return;
        };
        let Some(dst) = atlas.get_mut(dst_row..dst_row + TILE_PX * 4) else {
            return;
        };
        dst.copy_from_slice(src);
    }
}

fn build_atlas_from_jar(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let entries = index_zip_entries(bytes)?;
    if entries.is_empty() {
        return Err("no Minecraft block PNG entries found in archive".into());
    }

    // Start from our crisp procedural fallback so any missing tile stays clean!
    let mut atlas = build_procedural_atlas_rgba();
    let mut loaded_count = 0usize;
    let mut total_decompressed = 0usize;
    let mut pixel_budget = MAX_TOTAL_PIXELS;

    for &(tile_id, path) in JAR_TILE_PATHS {
        if let Some(&entry) = entries.get(path) {
            let png_bytes = extract_with_budget(bytes, entry, &mut total_decompressed)
                .map_err(|e| format!("{path}: {e}"))?;
            if let Some(tile) = decode_16x16_rgba(&png_bytes, &mut pixel_budget) {
                blit_tile(&mut atlas, tile_id, &tile);
                loaded_count += 1;
            }
        }
    }

    if loaded_count < MIN_REQUIRED_TILES {
        return Err(format!(
            "only decoded {loaded_count} block textures from archive (need at least {MIN_REQUIRED_TILES})"
        ));
    }

    // Composite lush green-tinted grass_block_side_overlay.png onto T_GRASS_SIDE (exact replay formula!).
    if let Some(&ov_entry) = entries.get(JAR_GRASS_SIDE_OVERLAY) {
        let png_bytes = extract_with_budget(bytes, ov_entry, &mut total_decompressed)
            .map_err(|e| format!("{JAR_GRASS_SIDE_OVERLAY}: {e}"))?;
        if let Some(ov) = decode_16x16_rgba(&png_bytes, &mut pixel_budget) {
            let t = T_GRASS_SIDE as usize;
            let dx = (t % ATLAS_COLS) * TILE_PX;
            let dy = (t / ATLAS_COLS) * TILE_PX;
            const TINT: [f32; 3] = [124.0 / 255.0, 189.0 / 255.0, 72.0 / 255.0];
            for y in 0..TILE_PX {
                for x in 0..TILE_PX {
                    let s = (y * TILE_PX + x) * 4;
                    let Some(ov_px) = ov.get(s..s + 4) else {
                        continue;
                    };
                    let a = ov_px[3] as f32 / 255.0;
                    if a > 0.01 {
                        let d = ((dy + y) * ATLAS_W + (dx + x)) * 4;
                        let Some(atlas_px) = atlas.get_mut(d..d + 4) else {
                            continue;
                        };
                        let or = ov_px[0] as f32 * TINT[0];
                        let og = ov_px[1] as f32 * TINT[1];
                        let ob = ov_px[2] as f32 * TINT[2];
                        atlas_px[0] =
                            (or * a + atlas_px[0] as f32 * (1.0 - a)).clamp(0.0, 255.0) as u8;
                        atlas_px[1] =
                            (og * a + atlas_px[1] as f32 * (1.0 - a)).clamp(0.0, 255.0) as u8;
                        atlas_px[2] =
                            (ob * a + atlas_px[2] as f32 * (1.0 - a)).clamp(0.0, 255.0) as u8;
                        atlas_px[3] = 255;
                    }
                }
            }
        }
    }

    // Keep water cleanly translucent so underwater sand/gravel/monuments shine through.
    {
        let t = T_WATER as usize;
        let dx = (t % ATLAS_COLS) * TILE_PX;
        let dy = (t / ATLAS_COLS) * TILE_PX;
        for y in 0..TILE_PX {
            for x in 0..TILE_PX {
                let d = ((dy + y) * ATLAS_W + (dx + x)) * 4;
                if let Some(px) = atlas.get_mut(d..d + 4) {
                    px[3] = px[3].min(176);
                }
            }
        }
    }

    Ok(atlas)
}
