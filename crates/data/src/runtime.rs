//! Runtime data directory resolution and initialization for `mc-data` and downstream
//! crates (`mc-worldgen`, `mc-loot`, `mc-advancements`, `beichen-menu`, `beichen-world`,
//! `beichen-player`, `beichen-via`).

use std::env;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::blob;

/// Error returned when runtime Minecraft data assets are missing, unreadable, or malformed.
#[derive(Debug, Clone)]
pub struct DataError(pub String);

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DataError {}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Set an explicit data root directory before [`init_from_env`] / lazy initialization.
/// Subsequent calls are no-ops once a directory is locked in.
pub fn set_data_dir(dir: &Path) {
    let _ = DATA_DIR.set(dir.to_path_buf());
}

/// Returns `true` if `mc-data` tables have already been loaded into memory.
pub fn is_initialized() -> bool {
    blob::is_initialized()
}

fn has_data_files(dir: &Path) -> bool {
    dir.join("data/blocks.json").is_file()
        || dir.join("blocks.json").is_file()
        || dir.join("crates/data/assets/blocks.json").is_file()
}

fn find_workspace_root_from(start: &Path) -> Option<PathBuf> {
    let mut cur = start.to_path_buf();
    loop {
        if cur.join("vanilla-data/data/blocks.json").is_file()
            || cur.join("crates/data/assets/blocks.json").is_file()
        {
            return Some(cur);
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

fn workspace_root_if_present() -> Option<PathBuf> {
    if let Ok(cwd) = env::current_dir()
        && let Some(root) = find_workspace_root_from(&cwd)
    {
        return Some(root);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest.parent().and_then(Path::parent)
        && has_data_files(root)
    {
        return Some(root.to_path_buf());
    }
    None
}

/// Resolve the active extracted data root directory.
///
/// Resolution order:
/// 1. Explicit directory set via [`init`] or [`set_data_dir`]
/// 2. `BEICHEN_DATA_DIR` environment variable (if set and non-empty)
/// 3. `./vanilla-data` relative to the current working directory
/// 4. Dev workspace fallback (`<workspace>/vanilla-data` or `<workspace>` when `crates/data/assets` exists)
pub fn resolve_data_dir() -> Result<PathBuf, DataError> {
    if let Some(dir) = DATA_DIR.get() {
        return Ok(dir.clone());
    }
    if let Ok(env_dir) = env::var("BEICHEN_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return Ok(p);
            }
            return Err(DataError(format!(
                "BEICHEN_DATA_DIR points to `{}` which does not exist or is not a directory.\n\
                 Extract local vanilla data first: `cargo run -p beichen-vanilla-extract -- extract --accept-eula`",
                p.display()
            )));
        }
    }
    let local = PathBuf::from("vanilla-data");
    if has_data_files(&local) {
        return Ok(local);
    }
    if let Some(root) = workspace_root_if_present() {
        let vd = root.join("vanilla-data");
        if has_data_files(&vd) {
            return Ok(vd);
        }
        if root.join("crates/data/assets/blocks.json").is_file() {
            return Ok(root);
        }
    }
    Err(DataError(
        "Missing extracted Minecraft runtime data directory.\n\
         Set `BEICHEN_DATA_DIR`, place extracted assets in `./vanilla-data/`, or run:\n\
         \n\
         \tcargo run -p beichen-vanilla-extract -- extract --accept-eula\n\
         \t(or pass `--extract --accept-eula` to the binary)"
            .to_owned(),
    ))
}

/// Resolve a subsystem directory or file inside the active data root, with an optional
/// dev fallback path relative to the workspace root (e.g. `crates/loot/assets`).
pub fn resolve_asset_path(
    runtime_rel: &str,
    dev_crate_rel: Option<&str>,
) -> Result<PathBuf, DataError> {
    let dir = resolve_data_dir()?;
    let candidate = dir.join(runtime_rel);
    if candidate.exists() {
        return Ok(candidate);
    }
    if dir.file_name().and_then(|s| s.to_str()) == Some("data")
        && let Some(parent) = dir.parent()
    {
        let p = parent.join(runtime_rel);
        if p.exists() {
            return Ok(p);
        }
    }
    if let Some(dev_rel) = dev_crate_rel {
        let dev_candidate = dir.join(dev_rel);
        if dev_candidate.exists() {
            return Ok(dev_candidate);
        }
        if let Some(root) = workspace_root_if_present() {
            let p = root.join(dev_rel);
            if p.exists() {
                return Ok(p);
            }
        }
    }
    Err(DataError(format!(
        "Missing runtime asset `{runtime_rel}` under `{}`.\n\
         Re-run extraction: `cargo run -p beichen-vanilla-extract -- extract --accept-eula`",
        dir.display()
    )))
}

/// Resolve a file inside the `data/` section of the active data directory.
pub(crate) fn resolve_data_file(base_dir: &Path, rel: &str) -> Result<PathBuf, DataError> {
    let candidates = [
        base_dir.join("data").join(rel),
        base_dir.join(rel),
        base_dir.join("crates/data/assets").join(rel),
    ];
    for c in &candidates {
        if c.exists() {
            return Ok(c.clone());
        }
    }
    Err(DataError(format!(
        "Missing data asset `{rel}` under `{}` (checked `data/{rel}`, `{rel}`, and `crates/data/assets/{rel}`).\n\
         Run `cargo run -p beichen-vanilla-extract -- extract --accept-eula` or set `BEICHEN_DATA_DIR`.",
        base_dir.display()
    )))
}

/// Initialize `mc-data` from an explicit data directory (`./vanilla-data`, `$BEICHEN_DATA_DIR`, etc.).
///
/// Idempotent once initialized. Returns `Err(DataError)` if the required files are missing
/// or fail validation.
pub fn init(data_dir: &Path) -> Result<(), DataError> {
    if blob::is_initialized() {
        return Ok(());
    }
    let _ = DATA_DIR.set(data_dir.to_path_buf());
    blob::init_from_dir(data_dir)
}

/// Initialize `mc-data` by resolving the data directory via [`resolve_data_dir`].
///
/// Idempotent once initialized.
pub fn init_from_env() -> Result<(), DataError> {
    if blob::is_initialized() {
        return Ok(());
    }
    let dir = resolve_data_dir()?;
    let _ = DATA_DIR.set(dir.clone());
    blob::init_from_dir(&dir)
}
