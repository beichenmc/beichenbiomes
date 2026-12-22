//! `beichen-profiler` — the built-in sampling profiler.
//!
//! Three parts, only the first is Linux-specific:
//!
//! - [`sampler`]: a wall-clock SIGPROF sampler. Registered threads only
//!   record their tid, stack bounds and name; the sample ring is allocated by
//!   [`Session::start`] for exactly the threads it selects and freed again on
//!   stop/drop. A timer thread signals each selected thread every
//!   `interval_us` and the signal handler walks frame pointers, bounded by
//!   the thread's registered stack bounds. On non-Linux (and on Linux
//!   architectures other than x86_64/aarch64) every entry point is a stub
//!   and [`Session::start`] returns `Err("sampling needs Linux")`.
//! - [`symbolize`]: resolves the sampled PCs off the sampled threads via
//!   [`register_code_range`] (which plugin owns the PC), `/proc/self/maps`,
//!   `addr2line` (DWARF with inlined frames), the ELF symbol table,
//!   `rustc-demangle` and `/tmp/perf-<pid>.map` for JIT code.
//! - [`report`]: the `beichen-profile/1` model plus tree aggregation and the
//!   three writers ([`report::write_json`], [`report::write_markdown`],
//!   [`report::write_html`]).
//!
//! `write_html` embeds the single-file viewer `assets/viewer.html` (written by
//! a parallel slice; the crate does not compile until it exists) and injects
//! the report JSON into the `<script type="application/json" id="profile-data">`
//! block that replaces the literal `<!--BEICHEN_PROFILE_DATA-->` marker.

/// Whether the in-process Linux/glibc `SIGPROF` signal sampler is compiled
/// into this build (`--features signal-sampler`). Production builds leave it
/// disabled and rely on always-on tick-phase instrumentation + external
/// `perf`/eBPF profiling.
pub const fn signal_sampler_compiled() -> bool {
    cfg!(all(
        feature = "signal-sampler",
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
}

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod sampler;
#[cfg(not(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub mod sampler {
    //! Stub when `signal-sampler` is disabled or on unsupported targets:
    //! zero signal handlers or unsafe stack-walking code are compiled in.

    pub use crate::report::{Frame, FrameTree, Node, Profile, SampleSet, SlowTick, ThreadProfile};

    const DISABLED_MSG: &str = if cfg!(not(feature = "signal-sampler")) {
        "in-process signal sampler is disabled in this build (compile with --features signal-profiler or use external perf/eBPF)"
    } else {
        "sampling needs Linux glibc x86_64/aarch64"
    };

    /// See the Linux implementation — records tid and stack bounds of the
    /// calling thread. No-op here.
    pub fn register_current_thread(_name: &str) {}

    /// Per-sample annotation produced by a caller-supplied function.
    /// `f` may only load atomics — it runs inside the signal handler.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Tags {
        /// Tick number the sample belongs to.
        pub tick: u64,
        /// Tick-phase id (index into the server's phase table).
        pub phase: u8,
        /// Kind of work the phase is doing (plugin-defined).
        pub work_kind: u8,
        /// Work identifier (entity id, plugin id, …).
        pub work_id: u64,
    }

    /// See the Linux implementation. No-op here.
    pub fn set_tag_fn(_f: fn() -> Tags) {}

    /// No signal sampler in this build.
    pub fn capture_tick_stack() -> Result<Vec<Frame>, String> {
        Err(DISABLED_MSG.into())
    }

    /// How the sampler reads stacks. Only kernel-checked `RemoteVm`
    /// (`process_vm_readv`) is supported; direct pointer dereference is never used.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StackReadMode {
        RemoteVm,
    }

    /// See the Linux implementation. Nothing is sampled here.
    pub fn stack_read_mode() -> StackReadMode {
        StackReadMode::RemoteVm
    }

    /// Which registered threads a session signals.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum ThreadFilter {
        /// The thread registered under the name `tick` only (default).
        #[default]
        Tick,
        /// Every registered thread.
        All,
    }

    /// Sampling session parameters.
    #[derive(Clone, Debug)]
    pub struct SamplerConfig {
        /// Wall-clock interval between two samples of each selected thread.
        pub interval_us: u32,
        /// Stack depth limit per sample.
        pub max_frames: usize,
        /// Threads to signal.
        pub threads: ThreadFilter,
        /// When set, samples of a tick are kept only if the tick was at least
        /// this long (forces `ThreadFilter::Tick`).
        pub only_ticks_over_ms: Option<u32>,
    }

    impl Default for SamplerConfig {
        fn default() -> Self {
            Self {
                interval_us: 4_000,
                max_frames: 128,
                threads: ThreadFilter::Tick,
                only_ticks_over_ms: None,
            }
        }
    }

    /// A live sampling session.
    pub struct Session {
        _private: (),
    }

    impl Session {
        /// Always `Err` when the signal sampler is disabled or unsupported.
        pub fn start(_config: SamplerConfig) -> Result<Session, String> {
            Err(DISABLED_MSG.to_string())
        }

        /// Record the wall time of a finished tick. Never called in practice.
        pub fn tick_finished(&self, _tick: u64, _wall_ns: u64) {}

        /// No session can exist here, so this is always a default profile.
        pub fn snapshot(&self) -> Profile {
            Profile::default()
        }

        /// No session can exist here, so this is always a default profile.
        pub fn stop(self) -> Profile {
            Profile::default()
        }
    }
}

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod code_range;

#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use code_range::register_code_range;

/// Publish a plugin's compiled image for symbolization. No-op without a sampler.
#[cfg(not(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub fn register_code_range(_start: usize, _end: usize, _source: &str) {}

pub mod report;
pub mod symbolize;

pub use report::{
    EntryRec, Frame, FrameTree, HostMeta, ImportRec, Meta, Node, PhaseRec, PluginMeta, PluginRec,
    Profile, ReportInput, SampleSet, SlowTick, SpikeRec, Symbols, ThreadProfile, VIEWER_HTML,
    build_tree, report_input_from_json, write_html, write_json, write_markdown,
};
#[cfg(all(
    feature = "signal-sampler",
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    debug_assertions
))]
pub use sampler::debug_rings_live;
pub use sampler::{
    SamplerConfig, Session, StackReadMode, Tags, ThreadFilter, capture_tick_stack, register_current_thread, set_tag_fn,
    stack_read_mode,
};

/// Monotonic on-CPU nanoseconds of the calling thread (`CLOCK_THREAD_CPUTIME_ID`),
/// without reading procfs. Returns `0` if the clock call fails or is unsupported.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[inline]
pub fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is writable stack memory and `CLOCK_THREAD_CPUTIME_ID` is standard on Linux.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    } else {
        0
    }
}

/// Non-Linux stub for [`thread_cpu_ns`].
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
#[inline]
pub fn thread_cpu_ns() -> u64 {
    0
}
