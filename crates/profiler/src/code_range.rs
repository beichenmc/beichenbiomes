//! Host-owned code ranges — which plugin owns which machine code.
//!
//! One wasmtime engine compiles every plugin's component, and the perf
//! map names each JIT function after the *function*, not the plugin
//! (`/tmp/perf-<pid>.map` is engine-global), so a sampled JIT PC alone cannot
//! say which plugin it belongs to. The plugin host therefore publishes each
//! component's compiled image through [`register_code_range`] right after
//! loading it, and the symbolizer (`crate::symbolize`, off the sampled
//! threads) looks the PC up here first.
//!
//! The table is a process-global behind a [`Mutex`]; it is written once per
//! plugin load and read only while symbolizing a batch of samples. The signal
//! handler never touches it — it stores raw PCs.
//!
//! Entries are retained for later symbolization of captured PCs. Newer
//! registrations win if a later component reuses an earlier image's address.

use std::sync::Mutex;

/// One registered image: `[start, end)` in the host address space, plus the
/// source bucket the symbolizer reports for a PC inside it.
#[derive(Clone, Debug)]
struct Range {
    start: usize,
    end: usize,
    source: String,
}

static RANGES: Mutex<Vec<Range>> = Mutex::new(Vec::new());

/// Publish the address range a plugin's compiled image occupies.
///
/// `source` is the report source bucket, normally `plugin:<name>`; the
/// symbolizer gives a PC inside the range that source. `start >= end` is
/// ignored. Cheap (one lock, one push) and called once per plugin load.
pub fn register_code_range(start: usize, end: usize, source: &str) {
    if start >= end {
        return;
    }
    let mut ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges.push(Range {
        start,
        end,
        source: source.to_owned(),
    });
}

/// The source bucket and image-relative offset for the newest range holding `pc`.
pub(crate) fn source_for(pc: u64) -> Option<(String, u64)> {
    let pc = usize::try_from(pc).ok()?;
    let ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges
        .iter()
        .rev()
        .find(|r| r.start <= pc && pc < r.end)
        .map(|r| (r.source.clone(), (pc - r.start) as u64))
}
