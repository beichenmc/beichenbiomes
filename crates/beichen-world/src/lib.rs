//! `beichen-world` — the loaded overworld and the vanilla world simulation
//! that runs on it.
//!
//! Two layers:
//!
//! - **State** ([`state`], [`chunkio`]): the resident chunk map
//!   (`World`), `level.dat`, region-keyed Anvil I/O workers, the light-engine
//!   adapter. Owned by the host's tick thread; pure data + I/O.
//! - **Simulation** ([`ticks`], [`fluid`], [`fire`], [`blocks`],
//!   [`behavior`], [`update`], [`spawn`], [`gamerules`], [`border`]):
//!   vanilla `ServerLevel` ports — scheduled/random ticks, flowing fluids,
//!   fire spread, per-block behavior, the world border model. These take a
//!   generic [`access::LevelAccess`] (the narrow `ServerLevel`/`LevelWriter`
//!   seam the host implements) rather than a concrete server type, so block
//!   code compiles to static dispatch and the crate has no upward dependency.
//!
//! `mc_world` (sibling `mc-*` crate) is the chunk *data model* — sections,
//! palettes, light, Anvil codec. This crate is everything about a live world
//! that vanilla keeps under `ServerLevel`/`LevelTicks`/`BlockBehaviour`.

pub mod access;
pub mod allay_vibration;
pub mod behavior;
pub mod neighbor;
pub mod blocks;
pub mod block_event;
pub mod piston_moving;
pub mod piston_push;
pub mod border;
pub mod saved_data;
pub mod savetrace;
pub mod brewing;
pub mod banner;
pub mod brushable;
pub mod decorated_pot;
pub mod beehive;
pub mod beacon;
pub mod conduit;
pub mod daylight_detector;
pub mod creaking_heart;
pub mod campfire;
pub mod chiseled_bookshelf;
pub mod chunk_map;
pub mod chunkio;
pub mod checkpoint;
pub mod cold_chunk;
pub mod easing;
pub mod dimension;
pub mod environment;
pub mod end_gateway;
pub mod entityio;
pub mod fswriter;
pub mod fire;
pub mod fluid;
pub mod fluid_regions;
pub mod fork_join;
pub mod chunkgen;
pub mod pregen;
pub mod old_chunks;
pub mod furnace;
pub mod game_event;
pub mod weather;
pub mod gamerules;
pub mod items_nbt;
pub mod item_components;
pub mod item_provider;
pub mod journal;
pub mod multiface;
pub mod command_block;
pub mod jukebox;
pub mod lectern;
pub mod note_block;
pub mod offline;
pub mod level;
pub mod list_container;
pub mod multi_arena;
pub mod portal;
pub mod playerdata;
pub mod postprocess;
pub mod probe;
pub mod potent_sulfur;
pub mod shelf;
pub mod shulker;
pub mod side_chain;
pub mod slot_container;
pub mod snapshot;
pub mod spawn;
pub mod stats;
pub mod spawner;
pub mod random_sequences;
pub mod trial_spawner;
pub mod vault;
pub mod state;
pub mod sculk_sensor;
pub mod sculk_catalyst;
pub mod sculk_shrieker;
pub mod sculk_spreader;
#[cfg(feature = "fleet-profile")]
pub mod tick_profile;
pub mod ticks;
pub mod tickets;
pub mod vibration;
pub mod warden_vibration;
pub mod update;
pub mod worldgen_shape;
pub mod poi;

pub use access::{LevelAccess, PlayerProbe};
pub use dimension::DimensionSpec;
pub use level::LevelId;
pub use multi_arena::{
    ArenaId, ArenaInstance, ArenaResetReport, ArenaStats, ArenaTemplate, MultiArenaPool,
    MultiArenaResetReport, MultiArenaStats,
};
pub use poi::{ChunkPoiScan, Occupancy, PoiManager, PoiRecord, PoiSection, PoiTypeDef};
pub use state::{ChunkPipelineStats, LevelDat, LoadedChunk, PregenCoverage, World};

/// Return the calling thread's cached allocator pages to the OS (`mi_collect(true)` on Linux mimalloc,
/// `malloc_trim(0)` on Linux glibc).
/// Safe and cheap to invoke once on worker idle transitions (`chunk-gen-*`, `chunk-io-*`, `gen-cache-maint`)
/// or between streamed pregen tiles.
pub fn trim_thread_allocator() {
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    {
        let _ = mimalloc::MiMalloc;
        // SAFETY: `mi_collect` is exported by `libmimalloc-sys` (`extended` feature) and collects
        // only the calling thread's mimalloc `theap`.
        unsafe {
            libmimalloc_sys::mi_collect(true);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim(0)` is a thread-safe glibc hint to release free arena pages to the OS.
        unsafe {
            malloc_trim(0);
        }
    }
}

/// Test-only allocation counter for the perf guards (AGENTS rule 11).
/// Compiled under `cfg(test)` only, so it never reaches a production binary.
#[cfg(test)]
pub mod alloc_probe;
