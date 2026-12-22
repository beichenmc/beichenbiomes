//! Unified datapack reader supporting both unpacked directories and `.zip` archives.
//!
//! Every datapack consumer across BeichenMC (`RegistrySet`, `FunctionLibrary`,
//! `PredicateLibrary`, `ItemModifierLibrary`, `LootTables`, enchantments,
//! dialogs, and `beichen-pregen`) reads through [`PackStack`] so `.zip` packs,
//! `pack.mcmeta` `overlays`, and `pack.mcmeta` `filter` masking behave
//! identically across every subsystem and each archive is opened only once per
//! boot or `/reload`.

pub mod meta;
pub mod zip;

use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;

pub use meta::{PackFilterPattern, PackFormatVersion, PackMeta, PackOverlay};
pub use zip::{ZipArchive, ZipEntry, MAX_ARCHIVE_BYTES, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES};

/// Maximum single file size read from an unpacked directory pack (16 MiB).
pub const MAX_DIR_FILE_BYTES: u64 = MAX_ENTRY_BYTES;

/// Whether `path` looks like a `.zip` file by extension (case-insensitive).
pub fn is_zip_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Whether `path` is a valid non-symlink datapack (either a directory with a
/// non-symlink `pack.mcmeta` file, or a `.zip` file containing root
/// `pack.mcmeta`).
pub fn is_valid_pack(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    if meta.file_type().is_dir() {
        let mcmeta = path.join("pack.mcmeta");
        return std::fs::symlink_metadata(&mcmeta)
            .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            .unwrap_or(false);
    }
    if meta.file_type().is_file() && is_zip_extension(path) {
        return ZipArchive::has_root_pack_mcmeta(path);
    }
    false
}

/// Discover every valid datapack (directory or `.zip`) directly inside `dir`,
/// returned as `(id, path)` sorted by `id`.
pub fn discover_packs_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut packs: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_valid_pack(p))
        .filter_map(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned())?;
            Some((name, p))
        })
        .collect();
    packs.sort_by(|a, b| a.0.cmp(&b.0));
    packs
}

/// Expand one CLI/config datapack argument: if `path` itself is a pack (a
/// directory containing `pack.mcmeta`, or a `.zip` archive), return `[path]`;
/// otherwise if it is a directory of packs (e.g. `run/datapacks`), return its
/// sorted child packs (both directories and `.zip`s).
pub fn expand_pack_arg(path: &Path) -> Vec<PathBuf> {
    if is_valid_pack(path) {
        return vec![path.to_path_buf()];
    }
    if path.is_dir() {
        let found: Vec<PathBuf> = discover_packs_in(path)
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        if !found.is_empty() {
            return found;
        }
        // Synthetic directory pack without `pack.mcmeta` (unit-test fixture with `data/`).
        if path.join("data").is_dir() {
            return vec![path.to_path_buf()];
        }
    }
    Vec::new()
}

/// One opened datapack — either an unpacked directory or a `.zip` archive.
#[derive(Debug, Clone)]
pub enum PackSource {
    Dir {
        id: String,
        root: PathBuf,
        meta: PackMeta,
    },
    Zip {
        id: String,
        path: PathBuf,
        archive: ZipArchive,
        meta: PackMeta,
    },
}

impl PackSource {
    /// Open a pack directory or `.zip` archive from disk.
    pub fn open(path: &Path) -> Result<Self, String> {
        let id = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let fs_meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("datapack {}: {e}", path.display()))?;
        if fs_meta.file_type().is_symlink() {
            return Err(format!("datapack {}: refusing symlink", path.display()));
        }
        if fs_meta.file_type().is_file() {
            let archive = ZipArchive::open(path)?;
            let meta = if archive.contains("pack.mcmeta") {
                let raw = archive.read_by_name("pack.mcmeta", 1024 * 1024)?;
                let text = String::from_utf8(raw)
                    .map_err(|e| format!("{}: pack.mcmeta is not UTF-8: {e}", path.display()))?;
                PackMeta::parse(&text)
                    .map_err(|e| format!("{}: {e}", path.display()))?
            } else {
                PackMeta::default()
            };
            let target = PackFormatVersion::current_data();
            if !meta.is_compatible(target) {
                return Err(format!(
                    "datapack `{id}` declares incompatible format {:?}..={:?} (server data format is {}.{})",
                    meta.min_format, meta.max_format, target.major, target.minor
                ));
            }
            return Ok(Self::Zip {
                id,
                path: path.to_path_buf(),
                archive,
                meta,
            });
        }
        if fs_meta.file_type().is_dir() {
            let mcmeta_path = path.join("pack.mcmeta");
            let meta = if std::fs::symlink_metadata(&mcmeta_path)
                .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                .unwrap_or(false)
            {
                let text = std::fs::read_to_string(&mcmeta_path)
                    .map_err(|e| format!("{}: {e}", mcmeta_path.display()))?;
                PackMeta::parse(&text)
                    .map_err(|e| format!("{}: {e}", mcmeta_path.display()))?
            } else {
                PackMeta::default()
            };
            let target = PackFormatVersion::current_data();
            if !meta.is_compatible(target) {
                return Err(format!(
                    "datapack `{id}` declares incompatible format {:?}..={:?} (server data format is {}.{})",
                    meta.min_format, meta.max_format, target.major, target.minor
                ));
            }
            return Ok(Self::Dir {
                id,
                root: path.to_path_buf(),
                meta,
            });
        }
        Err(format!("datapack {}: unsupported file type", path.display()))
    }

    /// Open a `.zip` pack directly from in-memory bytes (useful for tests/fuzzing).
    pub fn from_zip_bytes(id: impl Into<String>, bytes: Vec<u8>) -> Result<Self, String> {
        let id = id.into();
        let archive = ZipArchive::from_bytes(bytes)?;
        let meta = if archive.contains("pack.mcmeta") {
            let raw = archive.read_by_name("pack.mcmeta", 1024 * 1024)?;
            let text = String::from_utf8(raw)
                .map_err(|e| format!("{id}: pack.mcmeta is not UTF-8: {e}"))?;
            PackMeta::parse(&text).map_err(|e| format!("{id}: {e}"))?
        } else {
            PackMeta::default()
        };
        let target = PackFormatVersion::current_data();
        if !meta.is_compatible(target) {
            return Err(format!(
                "datapack `{id}` declares incompatible format {:?}..={:?} (server data format is {}.{})",
                meta.min_format, meta.max_format, target.major, target.minor
            ));
        }
        Ok(Self::Zip {
            id,
            path: PathBuf::from(&archive_placeholder_path()),
            archive,
            meta,
        })
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Dir { id, .. } | Self::Zip { id, .. } => id,
        }
    }

    pub fn display_path(&self) -> &Path {
        match self {
            Self::Dir { root, .. } => root,
            Self::Zip { path, .. } => path,
        }
    }

    pub fn meta(&self) -> &PackMeta {
        match self {
            Self::Dir { meta, .. } | Self::Zip { meta, .. } => meta,
        }
    }

    /// Whether this pack contains any `data/` root (base or active overlay).
    pub fn has_data_root(&self) -> bool {
        let target = PackFormatVersion::current_data();
        match self {
            Self::Dir { root, meta, .. } => {
                if root.join("data").is_dir() {
                    return true;
                }
                meta.active_overlays(target)
                    .into_iter()
                    .any(|ov| root.join(ov).join("data").is_dir())
            }
            Self::Zip { archive, meta, .. } => {
                let mut prefixes: Vec<String> = vec!["data/".to_string()];
                for ov in meta.active_overlays(target) {
                    prefixes.push(format!("{ov}/data/"));
                }
                archive
                    .entries()
                    .iter()
                    .any(|e| prefixes.iter().any(|p| e.name.starts_with(p)))
            }
        }
    }

    /// Collect all resources matching `data/<ns>/<layer>/**/*.<ext>` across this
    /// pack's base `data/` tree followed by each active `pack.mcmeta` overlay
    /// (later overlays win per id within this pack).
    ///
    /// Returns sorted `(id, rel_path_under_data_ns, bytes)` tuples where `id` is
    /// `"<ns>:<stem>"` and `rel_path_under_data_ns` is `"<layer>/<stem>.<ext>"`.
    pub fn collect_layer(
        &self,
        layer: &str,
        ext: &str,
        per_entry_max: u64,
    ) -> Result<Vec<(String, String, Vec<u8>)>, String> {
        let target = PackFormatVersion::current_data();
        let active_overlays = self.meta().active_overlays(target);
        let mut by_id: FxHashMap<String, (String, Vec<u8>)> = FxHashMap::default();

        match self {
            Self::Dir { root, .. } => {
                let mut roots = vec![root.join("data")];
                for ov in active_overlays {
                    roots.push(root.join(ov).join("data"));
                }
                for data_dir in roots {
                    collect_dir_layer(&data_dir, layer, ext, per_entry_max, &mut by_id)?;
                }
            }
            Self::Zip { archive, .. } => {
                let mut prefixes = vec!["data/".to_string()];
                for ov in active_overlays {
                    prefixes.push(format!("{ov}/data/"));
                }
                let mut budget = MAX_TOTAL_BYTES;
                for prefix in prefixes {
                    collect_zip_layer(
                        archive,
                        &prefix,
                        layer,
                        ext,
                        per_entry_max,
                        &mut budget,
                        &mut by_id,
                    )?;
                }
            }
        }

        let mut out: Vec<(String, String, Vec<u8>)> = by_id
            .into_iter()
            .map(|(id, (rel, bytes))| (id, rel, bytes))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

fn archive_placeholder_path() -> &'static str {
    "<memory.zip>"
}

/// An ordered stack of opened datapacks (low priority → high priority; later
/// packs override earlier ones and their `filter.block` patterns mask earlier
/// packs and vanilla).
#[derive(Debug, Clone, Default)]
pub struct PackStack {
    packs: Vec<PackSource>,
}

/// Output of [`PackStack::collect_latest`].
#[derive(Debug, Default)]
pub struct CollectedLayer {
    /// Merged resources keyed by `"<ns>:<stem>"` (later packs win).
    pub entries: FxHashMap<String, Vec<u8>>,
}

impl PackStack {
    pub fn empty() -> Self {
        Self { packs: Vec::new() }
    }

    pub fn from_sources(packs: Vec<PackSource>) -> Self {
        Self { packs }
    }

    /// Open every path in `paths`, failing on the first unreadable/corrupt pack.
    pub fn open_strict(paths: &[PathBuf]) -> Result<Self, String> {
        let mut packs = Vec::with_capacity(paths.len());
        for path in paths {
            packs.push(PackSource::open(path)?);
        }
        Ok(Self { packs })
    }

    /// Open every path in `paths`, logging and skipping unreadable packs (used
    /// by `/reload` so a single broken pack does not wipe the rest).
    pub fn open_lenient(paths: &[PathBuf]) -> Self {
        let mut packs = Vec::with_capacity(paths.len());
        for path in paths {
            match PackSource::open(path) {
                Ok(src) => packs.push(src),
                Err(e) => tracing::error!("Failed to open datapack {}: {e}", path.display()),
            }
        }
        Self { packs }
    }

    /// Open `strict_paths` strictly (failing on the first broken/incompatible
    /// pack) followed by `lenient_paths` leniently (logging and skipping broken
    /// or incompatible packs), deduplicating repeated paths while preserving
    /// order.
    pub fn open_layered(
        strict_paths: &[PathBuf],
        lenient_paths: &[PathBuf],
    ) -> Result<Self, String> {
        let mut packs = Vec::with_capacity(strict_paths.len() + lenient_paths.len());
        let mut seen: rustc_hash::FxHashSet<PathBuf> = rustc_hash::FxHashSet::default();
        for path in strict_paths {
            let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if !seen.insert(key) {
                continue;
            }
            packs.push(PackSource::open(path)?);
        }
        for path in lenient_paths {
            let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if !seen.insert(key) {
                continue;
            }
            match PackSource::open(path) {
                Ok(src) => packs.push(src),
                Err(e) => tracing::error!("Failed to open datapack {}: {e}", path.display()),
            }
        }
        Ok(Self { packs })
    }

    pub fn packs(&self) -> &[PackSource] {
        &self.packs
    }

    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    pub fn pack_ids(&self) -> Vec<String> {
        self.packs.iter().map(|p| p.id().to_string()).collect()
    }

    /// Whether a vanilla/base resource `id` (`"<ns>:<stem>"`) under `layer` with
    /// extension `ext` is masked by a pack's `filter.block` rule.
    pub fn is_vanilla_filtered(&self, layer: &str, id: &str, ext: &str) -> bool {
        let (ns, stem) = id.split_once(':').unwrap_or(("minecraft", id));
        let rel_path = if layer.is_empty() {
            format!("{stem}.{ext}")
        } else {
            format!("{layer}/{stem}.{ext}")
        };
        self.packs.iter().any(|p| p.meta().blocks(ns, &rel_path))
    }

    /// Collect `data/<ns>/<layer>/**/*.<ext>` in pack order (later packs win;
    /// a pack's `filter.block` strips matching entries from lower-priority packs).
    pub fn collect_latest(
        &self,
        layer: &str,
        ext: &str,
        per_entry_max: u64,
    ) -> Result<CollectedLayer, String> {
        let mut entries: FxHashMap<String, (String, String, Vec<u8>)> = FxHashMap::default();
        for pack in &self.packs {
            if !pack.meta().filters.is_empty() {
                entries.retain(|_, (ns, rel, _)| !pack.meta().blocks(ns, rel));
            }
            for (id, rel, bytes) in pack.collect_layer(layer, ext, per_entry_max)? {
                let ns = id.split_once(':').map(|(n, _)| n).unwrap_or("minecraft").to_string();
                entries.insert(id, (ns, rel, bytes));
            }
        }
        Ok(CollectedLayer {
            entries: entries.into_iter().map(|(k, (_, _, v))| (k, v)).collect(),
        })
    }

    /// Like [`Self::collect_latest`], but logs and skips pack read errors instead
    /// of aborting.
    pub fn collect_latest_lenient(
        &self,
        layer: &str,
        ext: &str,
        per_entry_max: u64,
    ) -> CollectedLayer {
        let mut entries: FxHashMap<String, (String, String, Vec<u8>)> = FxHashMap::default();
        for pack in &self.packs {
            if !pack.meta().filters.is_empty() {
                entries.retain(|_, (ns, rel, _)| !pack.meta().blocks(ns, rel));
            }
            match pack.collect_layer(layer, ext, per_entry_max) {
                Ok(items) => {
                    for (id, rel, bytes) in items {
                        let ns = id
                            .split_once(':')
                            .map(|(n, _)| n)
                            .unwrap_or("minecraft")
                            .to_string();
                        entries.insert(id, (ns, rel, bytes));
                    }
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to read `{layer}` from datapack `{}`: {e}",
                        pack.id()
                    );
                }
            }
        }
        CollectedLayer {
            entries: entries.into_iter().map(|(k, (_, _, v))| (k, v)).collect(),
        }
    }

    /// Collect additive layered files (such as `tags/*/*.json`) in pack order,
    /// returning every pack's document per id (clearing earlier entries when a
    /// higher-priority pack's `filter.block` masks that path).
    pub fn collect_layered(
        &self,
        layer: &str,
        ext: &str,
        per_entry_max: u64,
    ) -> Result<FxHashMap<String, Vec<Vec<u8>>>, String> {
        let mut entries: FxHashMap<String, (String, String, Vec<Vec<u8>>)> = FxHashMap::default();
        for pack in &self.packs {
            if !pack.meta().filters.is_empty() {
                entries.retain(|_, (ns, rel, _)| !pack.meta().blocks(ns, rel));
            }
            for (id, rel, bytes) in pack.collect_layer(layer, ext, per_entry_max)? {
                let ns = id
                    .split_once(':')
                    .map(|(n, _)| n)
                    .unwrap_or("minecraft")
                    .to_string();
                entries
                    .entry(id)
                    .or_insert_with(|| (ns, rel, Vec::new()))
                    .2
                    .push(bytes);
            }
        }
        Ok(entries.into_iter().map(|(k, (_, _, v))| (k, v)).collect())
    }

    /// Like [`Self::collect_layered`], logging and skipping errors per pack.
    pub fn collect_layered_lenient(
        &self,
        layer: &str,
        ext: &str,
        per_entry_max: u64,
    ) -> FxHashMap<String, Vec<Vec<u8>>> {
        let mut entries: FxHashMap<String, (String, String, Vec<Vec<u8>>)> = FxHashMap::default();
        for pack in &self.packs {
            if !pack.meta().filters.is_empty() {
                entries.retain(|_, (ns, rel, _)| !pack.meta().blocks(ns, rel));
            }
            match pack.collect_layer(layer, ext, per_entry_max) {
                Ok(items) => {
                    for (id, rel, bytes) in items {
                        let ns = id
                            .split_once(':')
                            .map(|(n, _)| n)
                            .unwrap_or("minecraft")
                            .to_string();
                        entries
                            .entry(id)
                            .or_insert_with(|| (ns, rel, Vec::new()))
                            .2
                            .push(bytes);
                    }
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to read `{layer}` from datapack `{}`: {e}",
                        pack.id()
                    );
                }
            }
        }
        entries.into_iter().map(|(k, (_, _, v))| (k, v)).collect()
    }
}

/// Convert UTF-8 bytes to `String`, stripping a leading UTF-8 BOM if present.
pub fn utf8_strip_bom(bytes: Vec<u8>) -> Result<String, std::string::FromUtf8Error> {
    let s = String::from_utf8(bytes)?;
    Ok(match s.strip_prefix('\u{FEFF}') {
        Some(stripped) => stripped.to_string(),
        None => s,
    })
}

fn is_valid_namespace(ns: &str) -> bool {
    !ns.is_empty()
        && ns
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
}

fn collect_dir_layer(
    data_dir: &Path,
    layer: &str,
    ext: &str,
    per_entry_max: u64,
    out: &mut FxHashMap<String, (String, Vec<u8>)>,
) -> Result<(), String> {
    if std::fs::symlink_metadata(data_dir)
        .map(|m| m.file_type().is_symlink() || !m.file_type().is_dir())
        .unwrap_or(true)
    {
        return Ok(());
    }
    let Ok(namespaces) = std::fs::read_dir(data_dir) else {
        return Ok(());
    };
    let mut ns_dirs: Vec<PathBuf> = namespaces.flatten().map(|e| e.path()).collect();
    ns_dirs.sort();
    for ns_path in ns_dirs {
        if std::fs::symlink_metadata(&ns_path)
            .map(|m| m.file_type().is_symlink() || !m.file_type().is_dir())
            .unwrap_or(true)
        {
            continue;
        }
        let Some(ns) = ns_path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if !is_valid_namespace(&ns) {
            continue;
        }
        let layer_dir = if layer.is_empty() {
            ns_path.clone()
        } else {
            ns_path.join(layer)
        };
        if std::fs::symlink_metadata(&layer_dir)
            .map(|m| m.file_type().is_symlink() || !m.file_type().is_dir())
            .unwrap_or(true)
        {
            continue;
        }
        let mut stack = vec![layer_dir.clone()];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.file_type().is_dir() {
                    stack.push(path);
                    continue;
                }
                if !meta.file_type().is_file()
                    || path.extension().and_then(|e| e.to_str()) != Some(ext)
                {
                    continue;
                }
                if meta.len() > per_entry_max {
                    tracing::warn!(
                        "Skipping oversized datapack file {} ({} bytes > {})",
                        path.display(),
                        meta.len(),
                        per_entry_max
                    );
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&layer_dir) else {
                    continue;
                };
                let stem = rel.with_extension("").to_string_lossy().replace('\\', "/");
                let id = format!("{ns}:{stem}");
                let rel_under_ns = if layer.is_empty() {
                    format!("{stem}.{ext}")
                } else {
                    format!("{layer}/{stem}.{ext}")
                };
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                out.insert(id, (rel_under_ns, bytes));
            }
        }
    }
    Ok(())
}

fn collect_zip_layer(
    archive: &ZipArchive,
    data_prefix: &str,
    layer: &str,
    ext: &str,
    per_entry_max: u64,
    budget: &mut u64,
    out: &mut FxHashMap<String, (String, Vec<u8>)>,
) -> Result<(), String> {
    let suffix = format!(".{ext}");
    let layer_prefix = if layer.is_empty() {
        String::new()
    } else {
        format!("{layer}/")
    };
    for entry in archive.entries() {
        let Some(after_data) = entry.name.strip_prefix(data_prefix) else {
            continue;
        };
        let Some((ns, rel_under_ns)) = after_data.split_once('/') else {
            continue;
        };
        if !is_valid_namespace(ns) {
            continue;
        }
        let Some(after_layer) = rel_under_ns.strip_prefix(&layer_prefix) else {
            continue;
        };
        let Some(stem) = after_layer.strip_suffix(&suffix) else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let bytes = archive.read_entry(entry, budget, per_entry_max)?;
        let id = format!("{ns}:{stem}");
        out.insert(id, (rel_under_ns.to_string(), bytes));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::build_zip;

    #[test]
    fn pack_stack_supports_zip_overlays_priority_and_filter() {
        let pack_a = build_zip(&[
            (
                "pack.mcmeta",
                br#"{"pack":{"description":"base","min_format":1,"max_format":200},"overlays":{"entries":[{"directory":"v26","min_format":120,"max_format":200}]}}"#,
                true,
            ),
            ("data/minecraft/loot_table/blocks/stone.json", br#"{"pools":[{"from":"base"}]}"#, true),
            ("v26/data/minecraft/loot_table/blocks/stone.json", br#"{"pools":[{"from":"overlay"}]}"#, true),
            ("data/minecraft/loot_table/blocks/dirt.json", br#"{"pools":[{"from":"a_dirt"}]}"#, false),
            ("data/demo/tags/function/tick.json", br#"{"values":["demo:a"]}"#, true),
        ]);
        let pack_b = build_zip(&[
            (
                "pack.mcmeta",
                br#"{"pack":{"description":"filter","min_format":1,"max_format":200},"filter":{"block":[{"namespace":"^minecraft$","path":"^loot_table/blocks/dirt\\.json$"}]}}"#,
                true,
            ),
            ("data/demo/tags/function/tick.json", br#"{"values":["demo:b"]}"#, true),
        ]);

        let stack = PackStack::from_sources(vec![
            PackSource::from_zip_bytes("pack_a.zip", pack_a).unwrap(),
            PackSource::from_zip_bytes("pack_b.zip", pack_b).unwrap(),
        ]);

        let loot = stack.collect_latest("loot_table", "json", MAX_ENTRY_BYTES).unwrap();
        // Overlay won over base inside pack_a
        assert_eq!(
            std::str::from_utf8(loot.entries.get("minecraft:blocks/stone").unwrap()).unwrap(),
            r#"{"pools":[{"from":"overlay"}]}"#
        );
        // pack_b filtered pack_a's dirt table AND flags vanilla dirt as filtered
        assert!(!loot.entries.contains_key("minecraft:blocks/dirt"));
        assert!(stack.is_vanilla_filtered("loot_table", "minecraft:blocks/dirt", "json"));
        assert!(!stack.is_vanilla_filtered("loot_table", "minecraft:blocks/stone", "json"));

        // Layered tags preserve both packs in order
        let tags = stack
            .collect_layered("tags/function", "json", MAX_ENTRY_BYTES)
            .unwrap();
        assert_eq!(tags.get("demo:tick").unwrap().len(), 2);
    }
}
