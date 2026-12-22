//! Runtime loader for Minecraft worldgen data (`worldgen/**`, `dimension/**`,
//! `tags/worldgen/**`, and `structure/**/*.nbt`).
//!
//! Replaces the old build-time `build.rs` embeddings so prebuilt `mc-worldgen`
//! binaries carry zero Mojang assets and instead load them on demand from the
//! local runtime data directory (`$BEICHEN_DATA_DIR`, `./vanilla-data/`, or dev
//! fallback `crates/worldgen/assets/`).

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use mc_data::DataError;
use memmap2::Mmap;

/// Lazy runtime slice handle backed by [`WorldgenAssets`].
///
/// Implements [`Deref`], [`AsRef`], and [`IntoIterator`] over `[(&'static str, &'static str)]`
/// so existing callers (`&TABLE`, `TABLE.len()`, `for (id, json) in TABLE`, `ids(TABLE)`)
/// work unchanged without copying.
#[derive(Clone, Copy)]
pub struct AssetTable(fn(&'static WorldgenAssets) -> &'static [(&'static str, &'static str)]);

impl AssetTable {
    #[inline]
    pub const fn new(
        get: fn(&'static WorldgenAssets) -> &'static [(&'static str, &'static str)],
    ) -> Self {
        Self(get)
    }

    #[inline]
    pub fn as_slice(self) -> &'static [(&'static str, &'static str)] {
        (self.0)(assets())
    }
}

impl Deref for AssetTable {
    type Target = [(&'static str, &'static str)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[(&'static str, &'static str)]> for AssetTable {
    #[inline]
    fn as_ref(&self) -> &[(&'static str, &'static str)] {
        self.as_slice()
    }
}

impl IntoIterator for AssetTable {
    type Item = &'static (&'static str, &'static str);
    type IntoIter = std::slice::Iter<'static, (&'static str, &'static str)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a> IntoIterator for &'a AssetTable {
    type Item = &'static (&'static str, &'static str);
    type IntoIter = std::slice::Iter<'static, (&'static str, &'static str)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

type TableSlice = &'static [(&'static str, &'static str)];
type NbtIndexSlice = &'static [(&'static str, u32, u32)];

/// Process-lifetime worldgen tables loaded from the runtime data directory.
pub struct WorldgenAssets {
    pub noise: TableSlice,
    pub density_function: TableSlice,
    pub noise_settings: TableSlice,
    pub material_rule: TableSlice,
    pub material_condition: TableSlice,
    pub multi_noise_biome_source_parameter_list: TableSlice,
    pub world_preset: TableSlice,
    pub dimension: TableSlice,
    pub configured_carver: TableSlice,
    pub biome: TableSlice,
    pub configured_feature: TableSlice,
    pub placed_feature: TableSlice,
    pub configured_feature_tags: TableSlice,
    pub block_state_provider: TableSlice,
    pub structure: TableSlice,
    pub structure_set: TableSlice,
    pub template_pool: TableSlice,
    pub processor_list: TableSlice,
    pub structure_tags: TableSlice,
    pub structure_nbt_index: NbtIndexSlice,
    pub structure_nbt_blob: &'static [u8],
}

static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();

/// Returns `true` if vanilla worldgen assets have already been loaded into memory.
pub fn is_initialized() -> bool {
    ASSETS.get().is_some()
}

/// Resolve the active `worldgen` asset root directory (`<data-dir>/worldgen` or dev fallback).
pub fn resolve_worldgen_dir() -> Result<PathBuf, DataError> {
    match mc_data::resolve_asset_path("worldgen", Some("crates/worldgen/assets")) {
        Ok(p) if p.join("worldgen/noise").is_dir() && p.join("dimension/overworld.json").is_file() => {
            Ok(p)
        }
        Ok(p) => Err(DataError(format!(
            "Incomplete worldgen runtime assets under `{}` (missing `worldgen/noise` or `dimension/overworld.json`).\n\
             Re-run extraction: `cargo run -p beichen-vanilla-extract -- extract --accept-eula`",
            p.display()
        ))),
        Err(err) => {
            let explicit_data_dir = std::env::var("BEICHEN_DATA_DIR")
                .ok()
                .is_some_and(|v| !v.trim().is_empty());
            if !explicit_data_dir {
                let crate_local = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
                if crate_local.join("worldgen/noise").is_dir()
                    && crate_local.join("dimension/overworld.json").is_file()
                {
                    return Ok(crate_local);
                }
            }
            Err(err)
        }
    }
}

/// Initialize worldgen runtime tables by resolving the active data directory.
///
/// Idempotent once initialized.
pub fn init() -> Result<(), DataError> {
    if ASSETS.get().is_some() {
        return Ok(());
    }
    let dir = resolve_worldgen_dir()?;
    init_from_dir(&dir)
}

/// Initialize worldgen runtime tables from an explicit `worldgen` root directory
/// (containing `worldgen/`, `dimension/`, `tags/worldgen/`, and `structure/`).
///
/// Idempotent once initialized.
pub fn init_from_dir(worldgen_dir: &Path) -> Result<(), DataError> {
    if ASSETS.get().is_some() {
        return Ok(());
    }
    let loaded = WorldgenAssets::load(worldgen_dir)?;
    let _ = ASSETS.set(loaded);
    Ok(())
}

#[inline]
pub(crate) fn assets() -> &'static WorldgenAssets {
    ASSETS.get_or_init(|| {
        let dir = resolve_worldgen_dir().unwrap_or_else(|e| panic!("mc-worldgen: {e}"));
        WorldgenAssets::load(&dir).unwrap_or_else(|e| panic!("mc-worldgen: {e}"))
    })
}

/// Look up one vanilla structure template's raw NBT bytes by id (`minecraft:...`).
pub fn structure_nbt(id: &str) -> Option<&'static [u8]> {
    let qualified = if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    };
    let a = assets();
    a.structure_nbt_index
        .binary_search_by(|(key, _, _)| (*key).cmp(qualified.as_str()))
        .ok()
        .map(|i| {
            let (_, offset, len) = a.structure_nbt_index[i];
            &a.structure_nbt_blob[offset as usize..(offset + len) as usize]
        })
}

/// Every loaded structure template id (sorted).
pub fn structure_nbt_ids() -> Vec<&'static str> {
    assets()
        .structure_nbt_index
        .iter()
        .map(|(id, _, _)| *id)
        .collect()
}

const CACHE_MAGIC: [u8; 8] = *b"BCWG0001";
const CACHE_FILE: &str = "beichen-worldgen.bin";
const CACHE_SCHEMA_VERSION: u32 = 1;
const CACHE_HEADER_LEN: usize = 56;

const JSON_DIRS: [&str; 19] = [
    "worldgen/noise",
    "worldgen/density_function",
    "worldgen/noise_settings",
    "worldgen/material_rule",
    "worldgen/material_condition",
    "worldgen/multi_noise_biome_source_parameter_list",
    "worldgen/world_preset",
    "dimension",
    "worldgen/carver",
    "worldgen/biome",
    "worldgen/feature",
    "worldgen/placed_feature",
    "tags/worldgen/feature",
    "worldgen/block_state_provider",
    "worldgen/structure",
    "worldgen/structure_set",
    "worldgen/template_pool",
    "worldgen/processor_list",
    "tags/worldgen/structure",
];

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn cache_path(root: &Path) -> PathBuf {
    if root.file_name().and_then(|n| n.to_str()) == Some("worldgen")
        && let Some(parent) = root.parent()
        && !parent.as_os_str().is_empty()
    {
        return parent.join(CACHE_FILE);
    }
    root.join(CACHE_FILE)
}

#[derive(Clone, Copy)]
struct FingerprintState {
    h0: u64,
    h1: u64,
    h2: u64,
    h3: u64,
}

impl FingerprintState {
    fn new() -> Self {
        Self {
            h0: 0xcbf2_9ce4_8422_2325,
            h1: 0x8422_2325_cbf2_9ce4,
            h2: 0x1000_0000_01b3_1337,
            h3: 0x9e37_79b9_7f4a_7c15,
        }
    }

    #[inline]
    fn fnv1a(state: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *state ^= b as u64;
            *state = state.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        Self::fnv1a(&mut self.h0, bytes);
        Self::fnv1a(&mut self.h1, bytes);
        self.h1 = self.h1.rotate_left(7);
        Self::fnv1a(&mut self.h2, bytes);
        self.h2 = self.h2.rotate_right(13);
        Self::fnv1a(&mut self.h3, bytes);
        self.h3 = self.h3.wrapping_add(0x9e37_79b9_7f4a_7c15);
    }

    fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&self.h0.to_le_bytes());
        out[8..16].copy_from_slice(&self.h1.to_le_bytes());
        out[16..24].copy_from_slice(&self.h2.to_le_bytes());
        out[24..32].copy_from_slice(&self.h3.to_le_bytes());
        out
    }
}

fn fingerprint_dir_rec(
    dir: &Path,
    prefix: &str,
    ext_suffix: &str,
    fp: &mut FingerprintState,
) -> Result<(), DataError> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading `{}`: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DataError(format!("reading entry in `{}`: {e}", dir.display())))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_dir() {
            let next = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            fingerprint_dir_rec(&path, &next, ext_suffix, fp)?;
            continue;
        }
        if !name.ends_with(ext_suffix) {
            continue;
        }
        fp.feed(prefix.as_bytes());
        fp.feed(b"/");
        fp.feed(name.as_bytes());
        if let Ok(meta) = fs::metadata(&path) {
            fp.feed(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                fp.feed(&dur.as_secs().to_le_bytes());
                fp.feed(&dur.subsec_nanos().to_le_bytes());
            }
        }
    }
    Ok(())
}

fn compute_fingerprint(root: &Path) -> Result<[u8; 32], DataError> {
    let mut fp = FingerprintState::new();
    fp.feed(mc_data::GAME_VERSION.as_bytes());
    fp.feed(&mc_data::PROTOCOL_VERSION.to_le_bytes());
    fp.feed(&CACHE_SCHEMA_VERSION.to_le_bytes());
    fp.feed(&[cfg!(target_endian = "little") as u8]);
    for rel in JSON_DIRS {
        fp.feed(rel.as_bytes());
        fp.feed(b"\0");
        fingerprint_dir_rec(&root.join(rel), "", ".json", &mut fp)?;
    }
    fp.feed(b"structure\0");
    fingerprint_dir_rec(&root.join("structure"), "", ".nbt", &mut fp)?;
    Ok(fp.finish())
}

struct OwnedWorldgenAssets {
    tables: [Vec<(String, String)>; 19],
    nbt_index: Vec<(String, u32, u32)>,
    nbt_blob: Vec<u8>,
}

impl OwnedWorldgenAssets {
    fn load_from_disk(root: &Path) -> Result<Self, DataError> {
        let (nbt_index, nbt_blob) = load_structure_nbt_owned(root)?;
        let mut tables: Vec<Vec<(String, String)>> = Vec::with_capacity(JSON_DIRS.len());
        for rel in JSON_DIRS {
            tables.push(load_json_table_owned(root, rel)?);
        }
        let tables: [Vec<(String, String)>; 19] = tables
            .try_into()
            .unwrap_or_else(|_| unreachable!("JSON_DIRS has 19 entries"));
        Ok(Self {
            tables,
            nbt_index,
            nbt_blob,
        })
    }

    fn into_leaked(self) -> WorldgenAssets {
        let leaked_tables: [TableSlice; 19] = self.tables.map(|entries| {
            let slice: Vec<(&'static str, &'static str)> = entries
                .into_iter()
                .map(|(k, v)| (leak_str(k), leak_str(v)))
                .collect();
            Box::leak(slice.into_boxed_slice()) as TableSlice
        });
        let nbt_index: Vec<(&'static str, u32, u32)> = self
            .nbt_index
            .into_iter()
            .map(|(id, off, len)| (leak_str(id), off, len))
            .collect();
        WorldgenAssets::from_parts(
            leaked_tables,
            Box::leak(nbt_index.into_boxed_slice()),
            Box::leak(self.nbt_blob.into_boxed_slice()),
        )
    }
}

fn collect_json_owned_rec(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, String)>,
) -> Result<(), DataError> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading `{}`: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DataError(format!("reading entry in `{}`: {e}", dir.display())))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let next = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            collect_json_owned_rec(&path, &next, out)?;
            continue;
        }
        let Some(file) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(stem) = file.strip_suffix(".json") else {
            continue;
        };
        let id = if prefix.is_empty() {
            format!("minecraft:{stem}")
        } else {
            format!("minecraft:{prefix}/{stem}")
        };
        let text = fs::read_to_string(&path)
            .map_err(|e| DataError(format!("reading `{}`: {e}", path.display())))?;
        out.push((id, text));
    }
    Ok(())
}

fn load_json_table_owned(root: &Path, rel: &str) -> Result<Vec<(String, String)>, DataError> {
    let dir = root.join(rel);
    let mut out = Vec::new();
    collect_json_owned_rec(&dir, "", &mut out)?;
    Ok(out)
}

fn collect_nbt_rec(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), DataError> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading `{}`: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DataError(format!("reading entry in `{}`: {e}", dir.display())))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_nbt_rec(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("nbt") {
            out.push(path);
        }
    }
    Ok(())
}

fn load_structure_nbt_owned(
    root: &Path,
) -> Result<(Vec<(String, u32, u32)>, Vec<u8>), DataError> {
    let base = root.join("structure");
    let mut files = Vec::new();
    collect_nbt_rec(&base, &mut files)?;
    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(&base).ok()?.to_string_lossy().replace('\\', "/");
            let stem = rel.strip_suffix(".nbt")?;
            Some((format!("minecraft:{stem}"), path))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut blob = Vec::new();
    let mut index = Vec::with_capacity(entries.len());
    for (id, path) in entries {
        let bytes = fs::read(&path)
            .map_err(|e| DataError(format!("reading `{}`: {e}", path.display())))?;
        let offset = u32::try_from(blob.len())
            .map_err(|_| DataError("worldgen structure NBT blob exceeds u32 length".into()))?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| DataError(format!("structure `{id}` exceeds u32 length")))?;
        blob.extend_from_slice(&bytes);
        index.push((id, offset, len));
    }

    Ok((index, blob))
}

fn read_u32(cursor: &mut &[u8]) -> Option<u32> {
    if cursor.len() < 4 {
        return None;
    }
    let val = u32::from_le_bytes(cursor[0..4].try_into().ok()?);
    *cursor = &cursor[4..];
    Some(val)
}

fn slice_str<'a>(pool: &'a str, off: u32, len: u32) -> Option<&'a str> {
    let start = off as usize;
    let end = start.checked_add(len as usize)?;
    pool.get(start..end)
}

/// Validate the full binary cache index before leaking the read-only mmap so a
/// corrupt or truncated file never leaks virtual memory or panics.
fn validate_index(pool: &str, nbt_len: usize, mut cursor: &[u8]) -> Option<()> {
    let table_count = read_u32(&mut cursor)? as usize;
    if table_count != JSON_DIRS.len() {
        return None;
    }
    for _ in 0..table_count {
        let count = read_u32(&mut cursor)? as usize;
        for _ in 0..count {
            let id_off = read_u32(&mut cursor)?;
            let id_len = read_u32(&mut cursor)?;
            let json_off = read_u32(&mut cursor)?;
            let json_len = read_u32(&mut cursor)?;
            slice_str(pool, id_off, id_len)?;
            slice_str(pool, json_off, json_len)?;
        }
    }
    let nbt_count = read_u32(&mut cursor)? as usize;
    for _ in 0..nbt_count {
        let id_off = read_u32(&mut cursor)?;
        let id_len = read_u32(&mut cursor)?;
        let blob_off = read_u32(&mut cursor)?;
        let blob_len = read_u32(&mut cursor)?;
        slice_str(pool, id_off, id_len)?;
        let end = (blob_off as usize).checked_add(blob_len as usize)?;
        if end > nbt_len {
            return None;
        }
    }
    if !cursor.is_empty() {
        return None;
    }
    Some(())
}

/// Attempt to load [`WorldgenAssets`] from a read-only `MAP_SHARED`
/// `beichen-worldgen.bin` cache. All JSON payloads and structure NBT blobs stay
/// in OS-shared `RssFile` page cache (0 B `RssAnon`).
fn try_load_cache(cache_file: &Path, expected_fp: &[u8; 32]) -> Option<WorldgenAssets> {
    let file = File::open(cache_file).ok()?;
    // SAFETY: `beichen-worldgen.bin` is written atomically via temp-file + rename
    // and never mutated in place while mapped.
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    #[cfg(unix)]
    {
        // Random-access worldgen JSON and structure NBT blobs: avoid sequential
        // kernel readahead so unused templates/structures stay paged out.
        let _ = mmap.advise(memmap2::Advice::Random);
    }
    let bytes: &[u8] = &mmap;
    if bytes.len() < CACHE_HEADER_LEN || bytes[0..8] != CACHE_MAGIC {
        return None;
    }
    if &bytes[8..40] != expected_fp {
        return None;
    }
    let pool_len = u64::from_le_bytes(bytes[40..48].try_into().ok()?) as usize;
    let nbt_len = u64::from_le_bytes(bytes[48..56].try_into().ok()?) as usize;
    let pool_end = CACHE_HEADER_LEN.checked_add(pool_len)?;
    let nbt_end = pool_end.checked_add(nbt_len)?;
    if nbt_end > bytes.len() {
        return None;
    }
    let pool_preview = std::str::from_utf8(&bytes[CACHE_HEADER_LEN..pool_end]).ok()?;
    validate_index(pool_preview, nbt_len, &bytes[nbt_end..])?;

    // Validation succeeded: leak the read-only mmap for `'static` lifetime so
    // every JSON string and structure NBT byte slice borrows directly from `RssFile`.
    let static_mmap: &'static Mmap = Box::leak(Box::new(mmap));
    let static_bytes: &'static [u8] = &static_mmap[..];
    let pool: &'static str = std::str::from_utf8(&static_bytes[CACHE_HEADER_LEN..pool_end]).ok()?;
    let nbt_blob: &'static [u8] = &static_bytes[pool_end..nbt_end];
    let mut cursor = &static_bytes[nbt_end..];

    let table_count = read_u32(&mut cursor)? as usize;
    if table_count != JSON_DIRS.len() {
        return None;
    }
    let mut tables: Vec<TableSlice> = Vec::with_capacity(JSON_DIRS.len());
    for _ in 0..table_count {
        let count = read_u32(&mut cursor)? as usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let id_off = read_u32(&mut cursor)?;
            let id_len = read_u32(&mut cursor)?;
            let json_off = read_u32(&mut cursor)?;
            let json_len = read_u32(&mut cursor)?;
            entries.push((
                slice_str(pool, id_off, id_len)?,
                slice_str(pool, json_off, json_len)?,
            ));
        }
        tables.push(Box::leak(entries.into_boxed_slice()));
    }
    let nbt_count = read_u32(&mut cursor)? as usize;
    let mut nbt_index = Vec::with_capacity(nbt_count);
    for _ in 0..nbt_count {
        let id_off = read_u32(&mut cursor)?;
        let id_len = read_u32(&mut cursor)?;
        let blob_off = read_u32(&mut cursor)?;
        let blob_len = read_u32(&mut cursor)?;
        nbt_index.push((slice_str(pool, id_off, id_len)?, blob_off, blob_len));
    }
    let tables: [TableSlice; 19] = tables.try_into().ok()?;
    Some(WorldgenAssets::from_parts(
        tables,
        Box::leak(nbt_index.into_boxed_slice()),
        nbt_blob,
    ))
}

/// Best-effort atomic write of `beichen-worldgen.bin`. Silently ignored if the
/// target directory is read-only.
fn try_write_cache(cache_file: &Path, fp: &[u8; 32], owned: &OwnedWorldgenAssets) -> bool {
    let mut str_pool = String::with_capacity(2 * 1024 * 1024);
    let mut index = Vec::with_capacity(64 * 1024);

    let push_str = |pool: &mut String, s: &str| -> Option<(u32, u32)> {
        let off = u32::try_from(pool.len()).ok()?;
        let len = u32::try_from(s.len()).ok()?;
        pool.push_str(s);
        Some((off, len))
    };

    index.extend_from_slice(&(owned.tables.len() as u32).to_le_bytes());
    for table in &owned.tables {
        let Ok(cnt) = u32::try_from(table.len()) else {
            return false;
        };
        index.extend_from_slice(&cnt.to_le_bytes());
        for (id, json) in table {
            let Some((id_off, id_len)) = push_str(&mut str_pool, id) else {
                return false;
            };
            let Some((json_off, json_len)) = push_str(&mut str_pool, json) else {
                return false;
            };
            index.extend_from_slice(&id_off.to_le_bytes());
            index.extend_from_slice(&id_len.to_le_bytes());
            index.extend_from_slice(&json_off.to_le_bytes());
            index.extend_from_slice(&json_len.to_le_bytes());
        }
    }
    let Ok(nbt_cnt) = u32::try_from(owned.nbt_index.len()) else {
        return false;
    };
    index.extend_from_slice(&nbt_cnt.to_le_bytes());
    for (id, blob_off, blob_len) in &owned.nbt_index {
        let Some((id_off, id_len)) = push_str(&mut str_pool, id) else {
            return false;
        };
        index.extend_from_slice(&id_off.to_le_bytes());
        index.extend_from_slice(&id_len.to_le_bytes());
        index.extend_from_slice(&blob_off.to_le_bytes());
        index.extend_from_slice(&blob_len.to_le_bytes());
    }

    let tmp = cache_file.with_extension(format!("bin.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let file = File::create(&tmp)?;
        let mut w = BufWriter::new(file);
        w.write_all(&CACHE_MAGIC)?;
        w.write_all(fp)?;
        w.write_all(&(str_pool.len() as u64).to_le_bytes())?;
        w.write_all(&(owned.nbt_blob.len() as u64).to_le_bytes())?;
        w.write_all(str_pool.as_bytes())?;
        w.write_all(&owned.nbt_blob)?;
        w.write_all(&index)?;
        w.flush()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, cache_file).is_err() {
        // On Windows, `rename` fails if the destination already exists.
        #[cfg(windows)]
        {
            let _ = fs::remove_file(cache_file);
            if fs::rename(&tmp, cache_file).is_ok() {
                return true;
            }
        }
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

impl WorldgenAssets {
    fn from_parts(
        tables: [TableSlice; 19],
        structure_nbt_index: NbtIndexSlice,
        structure_nbt_blob: &'static [u8],
    ) -> Self {
        let [
            noise,
            density_function,
            noise_settings,
            material_rule,
            material_condition,
            multi_noise_biome_source_parameter_list,
            world_preset,
            dimension,
            configured_carver,
            biome,
            configured_feature,
            placed_feature,
            configured_feature_tags,
            block_state_provider,
            structure,
            structure_set,
            template_pool,
            processor_list,
            structure_tags,
        ] = tables;
        Self {
            noise,
            density_function,
            noise_settings,
            material_rule,
            material_condition,
            multi_noise_biome_source_parameter_list,
            world_preset,
            dimension,
            configured_carver,
            biome,
            configured_feature,
            placed_feature,
            configured_feature_tags,
            block_state_provider,
            structure,
            structure_set,
            template_pool,
            processor_list,
            structure_tags,
            structure_nbt_index,
            structure_nbt_blob,
        }
    }

    fn load(root: &Path) -> Result<Self, DataError> {
        let fp = compute_fingerprint(root)?;
        let cpath = cache_path(root);
        if let Some(cached) = try_load_cache(&cpath, &fp) {
            return Ok(cached);
        }
        let owned = OwnedWorldgenAssets::load_from_disk(root)?;
        if try_write_cache(&cpath, &fp, &owned)
            && let Some(mapped) = try_load_cache(&cpath, &fp)
        {
            drop(owned);
            return Ok(mapped);
        }
        Ok(owned.into_leaked())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_worldgen_tree(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "beichen-worldgen-cache-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let wg = base.join("worldgen");
        for rel in JSON_DIRS {
            let dir = wg.join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("sample.json"),
                format!(r#"{{"dir":"{rel}","value":42}}"#),
            )
            .unwrap();
        }
        let struct_dir = wg.join("structure").join("village");
        fs::create_dir_all(&struct_dir).unwrap();
        fs::write(struct_dir.join("house.nbt"), b"\x0a\x00\x00test-nbt-payload").unwrap();
        (base, wg)
    }

    #[test]
    fn worldgen_mmap_cache_roundtrip_and_fingerprint_invalidation() {
        let (base, wg) = build_synthetic_worldgen_tree("roundtrip");
        let cpath = cache_path(&wg);
        assert_eq!(cpath, base.join(CACHE_FILE));
        assert!(!cpath.exists());

        // Cold load writes `beichen-worldgen.bin` and immediately mmaps it.
        let disk = OwnedWorldgenAssets::load_from_disk(&wg).unwrap();
        let loaded = WorldgenAssets::load(&wg).unwrap();
        assert!(cpath.is_file(), "beichen-worldgen.bin must be created on cold load");
        assert_eq!(loaded.noise.len(), 1);
        assert_eq!(loaded.noise[0].0, "minecraft:sample");
        assert_eq!(loaded.noise[0].1, disk.tables[0][0].1);
        assert_eq!(loaded.structure_nbt_index.len(), 1);
        assert_eq!(loaded.structure_nbt_index[0].0, "minecraft:village/house");
        assert_eq!(loaded.structure_nbt_blob, disk.nbt_blob.as_slice());

        // Warm hit succeeds with matching fingerprint.
        let fp1 = compute_fingerprint(&wg).unwrap();
        let warm = try_load_cache(&cpath, &fp1).expect("warm mmap cache hit");
        assert_eq!(warm.dimension[0].1, loaded.dimension[0].1);
        assert_eq!(warm.structure_nbt_blob, loaded.structure_nbt_blob);

        // Mutate a source JSON -> fingerprint changes -> stale cache rejected & rebuilt.
        let updated_json = r#"{"dir":"worldgen/noise","value":999,"extra":"changed"}"#;
        fs::write(wg.join("worldgen/noise/sample.json"), updated_json).unwrap();
        let fp2 = compute_fingerprint(&wg).unwrap();
        assert_ne!(fp1, fp2);
        assert!(
            try_load_cache(&cpath, &fp2).is_none(),
            "stale cache must be rejected when fingerprint changes"
        );
        let reloaded = WorldgenAssets::load(&wg).unwrap();
        assert_eq!(reloaded.noise[0].1, updated_json);

        // Corrupt cache file -> rejected gracefully without panic.
        let corrupt = base.join("corrupt.bin");
        fs::write(&corrupt, b"BCWG0001short").unwrap();
        assert!(try_load_cache(&corrupt, &fp2).is_none());

        let _ = fs::remove_dir_all(&base);
    }
}
