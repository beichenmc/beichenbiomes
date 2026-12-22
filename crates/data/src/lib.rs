//! `mc-data` — Minecraft 26.4.1 (protocol 779) wire constants and runtime-loaded
//! vanilla data tables (`OnceLock<DataStore>`).
//!
//! Protocol-specification integer constants (`PROTOCOL_VERSION`, `packets`,
//! `components`, `entity_event`, `entity_data` slot/serializer IDs) live directly
//! in checked-in Rust modules. All extracted Mojang game data tables (blocks,
//! items, entities, registries, synced registries, tags, `en_us` lang,
//! `block_transformer`, `command_roots`, `datapack_ids`, and entity metadata
//! class layouts) are loaded at runtime from `$BEICHEN_DATA_DIR` / `./vanilla-data/`
//! via [`init`] or [`init_from_env`].

#![deny(unsafe_code)]

pub mod block;
pub mod block_transformer;
pub mod command_roots;
pub mod components;
pub mod datapack_ids;
pub mod entity;
pub mod entity_data;
pub mod entity_event;
pub mod item;
pub mod javahash;
pub mod lang;
pub mod math;
pub mod pack;
pub mod packets;
pub mod registry;
pub mod registry_set;
pub mod synced;
pub mod tags;

pub(crate) mod blob;
mod entity_data_ids;
pub(crate) mod mmap_cache;
mod runtime;

pub use runtime::{
    DataError, init, init_from_env, is_initialized, resolve_asset_path, resolve_data_dir,
    set_data_dir,
};

/// Network protocol version this build targets.
pub const PROTOCOL_VERSION: i32 = 779;
/// Vanilla game version id, e.g. "26.4.1".
pub const GAME_VERSION: &str = "26.4.1";
/// Vanilla world/save data version.
pub const DATA_VERSION: i32 = 5141;
/// `Version` tag of `level.dat` (`PrimaryLevelData.writeVersionTag`): release name, series and stability.
pub const WORLD_VERSION_NAME: &str = "26.4.1";
pub const WORLD_VERSION_SERIES: &str = "main";
pub const WORLD_VERSION_STABLE: bool = true;
/// Release build timestamp as vanilla prints it (`WorldVersion.buildTime()`, `Date.toString()`).
pub const WORLD_VERSION_BUILD_TIME: &str = "Thu Dec 17 14:34:37 UTC 2026";
/// Resource pack format ("major.minor").
pub const PACK_VERSION_RESOURCE: &str = "104.0";
/// Data pack format ("major.minor").
pub const PACK_VERSION_DATA: &str = "129.0";
/// Known packs the server offers in ClientboundSelectKnownPacks (vanilla core pack).
pub const KNOWN_PACKS: &[(&str, &str, &str)] = &[("minecraft", "core", "26.4.1")];
