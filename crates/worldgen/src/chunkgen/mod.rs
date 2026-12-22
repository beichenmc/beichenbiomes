//! Live-integration chunk generation (W9): the `ChunkStatus` pyramid, the
//! proto-chunk cache and the per-worker driver that feeds the server's chunk
//! IO miss path.
//!
//! `beichen-world`'s generator pool spawns one [`driver::GenDriver`] per
//! thread; each thread owns its own `RandomState` and calls
//! [`driver::GenDriver::generate`] on jobs from the tick thread. See
//! [`cache`] for the status protocol and [`driver`] for the step bodies.

pub mod cache;
pub mod driver;
pub mod mobs_at;
mod start_index;
pub mod status;

pub use cache::{DecoBounds, DecoOrder, GenCache, GenStats, GenEntry, GenShell};
pub use driver::{
    cached_block, cached_entries, cached_proto, cached_status, deco_phase, GeneratedChunk,
    GenDriver, DECO_CONFLICT_RADIUS, DECO_PHASE_MODULUS, ENGINE_STATUS,
};
pub use status::{ChunkStatus, GENERATION_PYRAMID};
