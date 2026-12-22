//! `beichen-replay` — compact binary format (`.bcarena` / `.bcreplay`) and
//! zero-allocation tick-thread block-delta/pose/mob recorder for BeichenMC 3D
//! replays.
//!
//! Compiles identically on native targets (BeichenMC server) and
//! `wasm32-unknown-unknown` (browser 3D replay viewer) so both sides share one
//! exact binary contract and `mc-data` numeric `BlockState(u16)` IDs.

#![forbid(unsafe_code)]

pub mod format;
pub mod recorder;
mod v8;

pub use format::{
    ARENA_VERSION, ARCHIVE_VERSION, ArenaChunk, ArenaSection, ArenaSnapshot, BCARENA_MAGIC, BCREPLAY_MAGIC, BlockDelta,
    FORMAT_VERSION, HudDelta, HudState, INV_SLOTS, InvDelta, ItemMetaEntry, ItemSlot, MobSample,
    PoseSample, ProjectileSample, ReplayError, ReplayEvent, ReplayFile, ReplayHeader, ReplayMarker,
    RosterEntry, SECTION_VOXELS, arena_bits_per_entry, dimension, item_meta_flags, mob_flags,
    mob_kind, pose_flags, projectile_kind,
};
pub use recorder::{
    BlockDeltaSink, MAX_DELTAS, MAX_EVENTS, MAX_HUD_DELTAS, MAX_INV_DELTAS, MAX_ITEM_META,
    MAX_MARKERS, MAX_MOBS, MAX_POSES, MAX_PROJECTILES, MatchRecorder, ReplayRegion,
    coalesce_block_deltas,
};
